use crate::compiler::CompiledLadderFilterProcessor;
use crate::process::{ProcessError, ProcessSpec, ProcessorFailureKind};

use super::super::dsp::{MonoOversampler, OVERSAMPLER_CHUNK_FRAMES, OversamplingFactor};
use super::ValueSpan;

/// Nonlinear four-pole ladder filter with trapezoidal integration.
pub(crate) struct LadderFilterRuntime {
    os_sample_rate: f64,
    passband_compensation: f32,
    left: LadderChannel,
    right: LadderChannel,
}

struct LadderChannel {
    s: [f64; 4],
    y: [f64; 4],
    oversampler: MonoOversampler,
}

impl LadderChannel {
    fn new(oversampling: OversamplingFactor) -> Self {
        Self {
            s: [0.0; 4],
            y: [0.0; 4],
            oversampler: MonoOversampler::new(oversampling),
        }
    }

    fn reset(&mut self) {
        self.s = [0.0; 4];
        self.y = [0.0; 4];
        self.oversampler.reset();
    }
}

impl LadderFilterRuntime {
    pub(crate) fn new(compiled: &CompiledLadderFilterProcessor, spec: ProcessSpec) -> Self {
        let oversampling = OversamplingFactor::from(compiled.oversampling);
        Self {
            os_sample_rate: spec.sample_rate * oversampling.multiplier_f64(),
            passband_compensation: compiled.passband_compensation,
            left: LadderChannel::new(oversampling),
            right: LadderChannel::new(oversampling),
        }
    }

    pub(crate) fn process_mono(
        &mut self,
        cutoff: ValueSpan,
        resonance: ValueSpan,
        drive: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let Self {
            os_sample_rate,
            passband_compensation,
            left,
            ..
        } = self;
        process_channel(
            left,
            *os_sample_rate,
            *passband_compensation,
            cutoff,
            resonance,
            drive,
            buffer,
        )
    }

    pub(crate) fn process_stereo(
        &mut self,
        cutoff: ValueSpan,
        resonance: ValueSpan,
        drive: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let Self {
            os_sample_rate,
            passband_compensation,
            left: left_channel,
            right: right_channel,
            ..
        } = self;
        process_channel(
            left_channel,
            *os_sample_rate,
            *passband_compensation,
            cutoff,
            resonance,
            drive,
            left,
        )?;
        process_channel(
            right_channel,
            *os_sample_rate,
            *passband_compensation,
            cutoff,
            resonance,
            drive,
            right,
        )
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }
}

fn process_channel(
    channel: &mut LadderChannel,
    os_sample_rate: f64,
    passband_compensation: f32,
    cutoff: ValueSpan,
    resonance: ValueSpan,
    drive: ValueSpan,
    buffer: &mut [f32],
) -> Result<(), ProcessError> {
    let frames = buffer.len();
    if frames == 0 {
        return Ok(());
    }
    let LadderChannel { s, y, oversampler } = channel;
    let multiplier = oversampler.factor().multiplier_f32();
    let mut offset = 0;
    while offset < frames {
        let length = (frames - offset).min(OVERSAMPLER_CHUNK_FRAMES);
        let mut input = [0.0_f32; OVERSAMPLER_CHUNK_FRAMES];
        input[..length].copy_from_slice(&buffer[offset..offset + length]);
        oversampler.process_block(
            &input[..length],
            &mut buffer[offset..offset + length],
            |samples, _| {
                for (index, sample) in samples.iter_mut().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let position = (index as f32) / multiplier;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let frame = offset + position.floor() as usize;
                    let fraction = position.fract();
                    let next = (frame + 1).min(frames);
                    let cutoff = interpolate(cutoff, frame, next, frames, fraction);
                    let resonance = interpolate(resonance, frame, next, frames, fraction);
                    let drive = interpolate(drive, frame, next, frames, fraction);
                    let coefficients = coefficients(
                        os_sample_rate,
                        cutoff,
                        resonance,
                        drive,
                        passband_compensation,
                    );
                    *sample = process_sample(*sample, coefficients, s, y);
                }
            },
        );
        offset += length;
    }
    if buffer.iter().all(|sample| sample.is_finite()) {
        Ok(())
    } else {
        Err(non_finite())
    }
}

fn interpolate(span: ValueSpan, frame: usize, next: usize, frames: usize, fraction: f32) -> f32 {
    if fraction == 0.0 {
        return span.value_at(frame, frames);
    }
    let current = span.value_at(frame, frames);
    current + (span.value_at(next, frames) - current) * fraction
}

#[derive(Clone, Copy)]
struct LadderCoefficients {
    g: f64,
    feedback: f64,
    input_gain: f64,
}

fn coefficients(
    os_sample_rate: f64,
    cutoff_hz: f32,
    resonance: f32,
    drive: f32,
    passband_compensation: f32,
) -> LadderCoefficients {
    let cutoff = f64::from(cutoff_hz).clamp(10.0, os_sample_rate * 0.49);
    let g = (std::f64::consts::PI * cutoff / os_sample_rate).tan();
    let feedback = 4.0 * f64::from(resonance.clamp(0.0, 1.0));
    let input_gain = 10.0_f64.powf(f64::from(drive.clamp(0.0, 1.0)) * 24.0 / 20.0)
        * (1.0 + f64::from(passband_compensation.clamp(0.0, 1.0)) * feedback);
    LadderCoefficients {
        g,
        feedback,
        input_gain,
    }
}

fn process_sample(
    input: f32,
    coefficients: LadderCoefficients,
    state: &mut [f64; 4],
    solution: &mut [f64; 4],
) -> f32 {
    let integrator = coefficients.g;
    let feedback = coefficients.feedback;
    let driven = coefficients.input_gain * f64::from(input);
    for _ in 0..2 {
        let feedback_input = driven - feedback * solution[3];
        let feedback_tanh = feedback_input.tanh();
        let feedback_slope = 1.0 - feedback_tanh * feedback_tanh;
        let mut stage_tanh = [0.0_f64; 4];
        let mut stage_slope = [0.0_f64; 4];
        for index in 0..4 {
            stage_tanh[index] = solution[index].tanh();
            stage_slope[index] = 1.0 - stage_tanh[index] * stage_tanh[index];
        }
        let mut residual = [0.0_f64; 4];
        residual[0] = solution[0] - state[0] - integrator * (feedback_tanh - stage_tanh[0]);
        for index in 1..4 {
            residual[index] = solution[index]
                - state[index]
                - integrator * (stage_tanh[index - 1] - stage_tanh[index]);
        }
        let diagonal = [
            1.0 + integrator * stage_slope[0],
            1.0 + integrator * stage_slope[1],
            1.0 + integrator * stage_slope[2],
            1.0 + integrator * stage_slope[3],
        ];
        let off_diagonal = [
            0.0,
            integrator * stage_slope[0],
            integrator * stage_slope[1],
            integrator * stage_slope[2],
        ];
        let feedback_column = integrator * feedback * feedback_slope;
        let first = -residual[0] / diagonal[0];
        let first_feedback = feedback_column / diagonal[0];
        let second = (-residual[1] + off_diagonal[1] * first) / diagonal[1];
        let second_feedback = off_diagonal[1] * first_feedback / diagonal[1];
        let third = (-residual[2] + off_diagonal[2] * second) / diagonal[2];
        let third_feedback = off_diagonal[2] * second_feedback / diagonal[2];
        let correction3 = (-residual[3] + off_diagonal[3] * third)
            / (diagonal[3] + off_diagonal[3] * third_feedback);
        solution[0] += first - first_feedback * correction3;
        solution[1] += second - second_feedback * correction3;
        solution[2] += third - third_feedback * correction3;
        solution[3] += correction3;
    }
    for index in 0..4 {
        state[index] = 2.0 * solution[index] - state[index];
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        solution[3] as f32
    }
}

fn invalid_state() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::InvalidState,
    }
}

fn non_finite() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::NonFinite,
    }
}

#[cfg(test)]
mod tests {
    use super::LadderFilterRuntime;
    use crate::compiler::{CompiledLadderFilterParameters, CompiledLadderFilterProcessor};
    use crate::definition::OversamplingModeDefinition;
    use crate::parameter::ParameterHandle;
    use crate::process::ProcessSpec;
    use crate::runtime::modulation::ValueSpan;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn compiled(oversampling: OversamplingModeDefinition) -> CompiledLadderFilterProcessor {
        CompiledLadderFilterProcessor {
            parameters: CompiledLadderFilterParameters {
                cutoff: ParameterHandle::new(0),
                resonance: ParameterHandle::new(1),
                drive: ParameterHandle::new(2),
            },
            effective_max_cutoff_hz: 20_000.0,
            passband_compensation: 0.5,
            oversampling,
        }
    }

    fn runtime(oversampling: OversamplingModeDefinition, block_size: usize) -> LadderFilterRuntime {
        LadderFilterRuntime::new(
            &compiled(oversampling),
            ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid process spec"),
        )
    }

    fn compensated_runtime(block_size: usize) -> LadderFilterRuntime {
        let mut compiled = compiled(OversamplingModeDefinition::X2);
        compiled.passband_compensation = 1.0;
        LadderFilterRuntime::new(
            &compiled,
            ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid process spec"),
        )
    }

    fn sine(frequency_hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
                #[allow(clippy::cast_possible_truncation)]
                {
                    0.01 * phase.sin() as f32
                }
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    fn subspan(span: ValueSpan, offset: usize, end: usize, frames: usize) -> ValueSpan {
        ValueSpan::linear(span.value_at(offset, frames), span.value_at(end, frames))
    }

    fn zero_crossing_frequency(samples: &[f32]) -> f64 {
        let mut crossings = Vec::new();
        for index in 1..samples.len() {
            if samples[index - 1] <= 0.0 && samples[index] > 0.0 {
                #[allow(clippy::cast_precision_loss)]
                let position = (index - 1) as f64
                    + f64::from(-samples[index - 1])
                        / f64::from(samples[index] - samples[index - 1]);
                crossings.push(position);
            }
        }
        let periods = crossings.len().saturating_sub(1);
        assert!(periods > 20, "not enough zero crossings: {periods}");
        let span = crossings[crossings.len() - 1] - crossings[0];
        #[allow(clippy::cast_precision_loss)]
        {
            48_000.0 * periods as f64 / span
        }
    }

    #[test]
    fn maximum_resonance_self_oscillates_at_the_cutoff() {
        let mut runtime = runtime(OversamplingModeDefinition::X2, 4_096);
        let mut buffer = vec![0.0; 96_000];
        buffer[0] = 1.0;
        runtime
            .process_mono(span(1_000.0), span(1.0), span(0.0), &mut buffer)
            .expect("self oscillation renders");
        let tail = &buffer[48_000..];
        let frequency = zero_crossing_frequency(tail);
        assert!(
            (frequency - 1_000.0).abs() < 2.0,
            "self oscillation at {frequency} Hz"
        );
        let maximum = tail
            .iter()
            .fold(0.0_f32, |value, sample| value.max(sample.abs()));
        assert!(maximum < 2.0, "self oscillation amplitude {maximum}");
    }

    #[test]
    fn passband_compensation_holds_the_low_frequency_gain() {
        let input = sine(100.0, 48_000);
        let measure = |resonance: f32| {
            let mut runtime = compensated_runtime(4_096);
            let mut buffer = input.clone();
            runtime
                .process_mono(span(1_000.0), span(resonance), span(0.0), &mut buffer)
                .expect("ladder filter renders");
            rms(&buffer[24_000..])
        };
        let minimum = measure(0.0);
        let compensated = measure(0.875);
        let difference_db = 20.0 * (compensated / minimum).log10();
        assert!(
            difference_db.abs() < 0.5,
            "passband gain changed by {difference_db} dB"
        );
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.13).sin() * 0.4)
            .collect();
        let cutoff = ValueSpan::linear(200.0, 8_000.0);
        let resonance = ValueSpan::linear(0.1, 0.9);
        let drive = ValueSpan::linear(0.0, 1.0);
        let frames = input.len();

        let mut whole = input.clone();
        let mut whole_runtime = runtime(OversamplingModeDefinition::X4, 256);
        whole_runtime
            .process_mono(cutoff, resonance, drive, &mut whole)
            .expect("whole block renders");

        for block_size in [1_usize, 16, 32, 128] {
            let mut split = input.clone();
            let mut split_runtime = runtime(OversamplingModeDefinition::X4, block_size);
            let mut offset = 0;
            while offset < frames {
                let end = (offset + block_size).min(frames);
                split_runtime
                    .process_mono(
                        subspan(cutoff, offset, end, frames),
                        subspan(resonance, offset, end, frames),
                        subspan(drive, offset, end, frames),
                        &mut split[offset..end],
                    )
                    .expect("split block renders");
                offset = end;
            }
            let difference = whole
                .iter()
                .zip(&split)
                .map(|(left, right)| (left - right).abs())
                .fold(0.0_f32, f32::max);
            assert!(difference < 1.0e-5, "block {block_size}: {difference}");
        }

        whole_runtime.reset();
        let mut repeated = input;
        whole_runtime
            .process_mono(cutoff, resonance, drive, &mut repeated)
            .expect("reset block renders");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }
}
