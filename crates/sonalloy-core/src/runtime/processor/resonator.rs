use crate::compiler::{CompiledResonatorProcessor, GeneratorOutputMode};
use crate::process::ProcessError;
use crate::runtime::dsp::db_to_linear;

use super::super::dsp::DcBlocker;
use super::super::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader, thiran1_phase_delay,
};
use super::ValueSpan;

const LOOP_DC_CUTOFF_HZ: f64 = 5.0;

pub(crate) struct ResonatorRuntime {
    sample_rate: f32,
    max_delay_frames: usize,
    left: ResonatorChannel,
    right: Option<ResonatorChannel>,
}

struct ResonatorChannel {
    delay: FractionalDelayLine,
    reader: FractionalDelayReader,
    damping_state: f32,
    dc_blocker: DcBlocker,
    cached_delay_frequency: f32,
    cached_delay_damping_coefficient: f32,
    cached_delay_frames: f32,
    cached_feedback_decay: f32,
    cached_feedback_frequency: f32,
    cached_feedback: f32,
}

impl ResonatorRuntime {
    pub(crate) fn new(
        compiled: &CompiledResonatorProcessor,
        output_mode: GeneratorOutputMode,
    ) -> Self {
        Self {
            sample_rate: compiled.sample_rate,
            max_delay_frames: compiled.max_delay_frames,
            left: ResonatorChannel::new(compiled.max_delay_frames, compiled.sample_rate),
            right: match output_mode {
                GeneratorOutputMode::Mono => None,
                GeneratorOutputMode::Stereo => Some(ResonatorChannel::new(
                    compiled.max_delay_frames,
                    compiled.sample_rate,
                )),
            },
        }
    }

    pub(crate) fn process_mono(
        &mut self,
        frequency_hz: ValueSpan,
        decay_seconds: ValueSpan,
        damping: ValueSpan,
        mix: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        process_channel(
            &mut self.left,
            self.sample_rate,
            self.max_delay_frames,
            frequency_hz,
            decay_seconds,
            damping,
            mix,
            buffer,
        )
    }

    pub(crate) fn process_stereo(
        &mut self,
        frequency_hz: ValueSpan,
        decay_seconds: ValueSpan,
        damping: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        process_channel(
            &mut self.left,
            self.sample_rate,
            self.max_delay_frames,
            frequency_hz,
            decay_seconds,
            damping,
            mix,
            left,
        )?;
        let right_channel = self.right.as_mut().ok_or(ProcessError::invalid_state())?;
        process_channel(
            right_channel,
            self.sample_rate,
            self.max_delay_frames,
            frequency_hz,
            decay_seconds,
            damping,
            mix,
            right,
        )
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        if let Some(right) = &mut self.right {
            right.reset();
        }
    }
}

impl ResonatorChannel {
    fn new(max_delay_frames: usize, sample_rate: f32) -> Self {
        Self {
            delay: FractionalDelayLine::new(max_delay_frames),
            reader: FractionalDelayReader::new(DelayInterpolationMode::Thiran1),
            damping_state: 0.0,
            dc_blocker: DcBlocker::new(f64::from(sample_rate), LOOP_DC_CUTOFF_HZ),
            cached_delay_frequency: f32::NAN,
            cached_delay_damping_coefficient: f32::NAN,
            cached_delay_frames: 1.0,
            cached_feedback_decay: f32::NAN,
            cached_feedback_frequency: f32::NAN,
            cached_feedback: 0.0,
        }
    }

    fn reset(&mut self) {
        self.delay.reset();
        self.reader.reset();
        self.damping_state = 0.0;
        self.dc_blocker.reset();
        self.cached_delay_frequency = f32::NAN;
        self.cached_delay_damping_coefficient = f32::NAN;
        self.cached_delay_frames = 1.0;
        self.cached_feedback_decay = f32::NAN;
        self.cached_feedback_frequency = f32::NAN;
        self.cached_feedback = 0.0;
    }

    fn delay_frames(
        &mut self,
        sample_rate: f32,
        max_delay: f32,
        frequency: f32,
        damping_coefficient: f32,
    ) -> Result<f32, ProcessError> {
        if frequency.to_bits() != self.cached_delay_frequency.to_bits()
            || damping_coefficient.to_bits() != self.cached_delay_damping_coefficient.to_bits()
        {
            #[allow(clippy::cast_possible_truncation)]
            let delay_frames = compensated_delay(
                self,
                f64::from(sample_rate),
                f64::from(frequency),
                f64::from(damping_coefficient),
            )?
            .clamp(1.0, f64::from(max_delay)) as f32;
            self.cached_delay_frequency = frequency;
            self.cached_delay_damping_coefficient = damping_coefficient;
            self.cached_delay_frames = delay_frames;
        }
        Ok(self.cached_delay_frames)
    }

    fn feedback(&mut self, decay: f32, frequency: f32) -> f32 {
        if decay.to_bits() != self.cached_feedback_decay.to_bits()
            || frequency.to_bits() != self.cached_feedback_frequency.to_bits()
        {
            self.cached_feedback = db_to_linear(-60.0 / (decay * frequency));
            self.cached_feedback_decay = decay;
            self.cached_feedback_frequency = frequency;
        }
        self.cached_feedback
    }

    #[inline]
    fn process_sample(
        &mut self,
        input: f32,
        delay_frames: f32,
        damping_coefficient: f32,
        feedback: f32,
        mix: f32,
    ) -> Result<f32, ProcessError> {
        let delayed = self.delay.read_with(&mut self.reader, delay_frames)?;
        self.damping_state =
            (1.0 - damping_coefficient) * delayed + damping_coefficient * self.damping_state;
        let dc_free = self.dc_blocker.process(self.damping_state);
        let next = soft_limit(input + feedback * dc_free);
        self.delay.write(next)?;
        let output = input + (dc_free - input) * mix;
        if !output.is_finite() {
            return Err(ProcessError::non_finite());
        }
        Ok(output)
    }
}

#[allow(clippy::too_many_arguments)]
fn process_channel(
    channel: &mut ResonatorChannel,
    sample_rate: f32,
    max_delay_frames: usize,
    frequency_hz: ValueSpan,
    decay_seconds: ValueSpan,
    damping: ValueSpan,
    mix: ValueSpan,
    buffer: &mut [f32],
) -> Result<(), ProcessError> {
    let frames = buffer.len();
    if frames == 0 {
        return Ok(());
    }
    #[allow(clippy::cast_precision_loss)]
    let max_delay = max_delay_frames as f32 - 1.0;
    if frequency_hz.is_constant()
        && decay_seconds.is_constant()
        && damping.is_constant()
        && mix.is_constant()
    {
        let frequency = frequency_hz.start;
        let decay = decay_seconds.start;
        let damping = damping.start;
        let mix = mix.start;
        if !buffer[0].is_finite()
            || !frequency.is_finite()
            || !decay.is_finite()
            || !damping.is_finite()
            || !mix.is_finite()
            || frequency <= 0.0
            || decay <= 0.0
        {
            return Err(ProcessError::non_finite());
        }
        let damping_coefficient = damping * 0.85;
        let delay_frames =
            channel.delay_frames(sample_rate, max_delay, frequency, damping_coefficient)?;
        let feedback = channel.feedback(decay, frequency);
        for sample in buffer.iter_mut() {
            let input = *sample;
            if !input.is_finite() {
                return Err(ProcessError::non_finite());
            }
            *sample =
                channel.process_sample(input, delay_frames, damping_coefficient, feedback, mix)?;
        }
        return Ok(());
    }

    for (index, sample) in buffer.iter_mut().enumerate() {
        let input = *sample;
        let frequency = frequency_hz.value_at(index, frames);
        let decay = decay_seconds.value_at(index, frames);
        let damping = damping.value_at(index, frames);
        let mix = mix.value_at(index, frames);
        if !input.is_finite()
            || !frequency.is_finite()
            || !decay.is_finite()
            || !damping.is_finite()
            || !mix.is_finite()
            || frequency <= 0.0
            || decay <= 0.0
        {
            return Err(ProcessError::non_finite());
        }

        let damping_coefficient = damping * 0.85;
        let delay_frames =
            channel.delay_frames(sample_rate, max_delay, frequency, damping_coefficient)?;
        let feedback = channel.feedback(decay, frequency);
        *sample =
            channel.process_sample(input, delay_frames, damping_coefficient, feedback, mix)?;
    }
    Ok(())
}

fn compensated_delay(
    channel: &ResonatorChannel,
    sample_rate: f64,
    frequency: f64,
    damping_coefficient: f64,
) -> Result<f64, ProcessError> {
    let omega = std::f64::consts::TAU * frequency / sample_rate;
    let phase_delay =
        (damping_coefficient * omega.sin()).atan2(1.0 - damping_coefficient * omega.cos()) / omega;
    let dc_delay = -channel.dc_blocker.phase_lead_rad(omega) / omega;
    let target = sample_rate / frequency - phase_delay - dc_delay;
    let mut delay = target;
    for _ in 0..3 {
        #[allow(clippy::cast_possible_truncation)]
        let effective = thiran1_phase_delay(delay as f32, omega)?;
        delay += target - effective;
    }
    Ok(delay)
}

fn soft_limit(value: f32) -> f32 {
    if value.abs() <= 1.0 {
        value
    } else {
        value.signum() * (1.0 + (value.abs() - 1.0).tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::ResonatorRuntime;
    use crate::compiler::{
        CompiledResonatorParameters, CompiledResonatorProcessor, GeneratorOutputMode,
    };
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn runtime() -> ResonatorRuntime {
        ResonatorRuntime::new(
            &CompiledResonatorProcessor {
                parameters: CompiledResonatorParameters {
                    frequency_hz: ParameterHandle::new(0),
                    decay_seconds: ParameterHandle::new(1),
                    damping: ParameterHandle::new(2),
                    mix: ParameterHandle::new(3),
                },
                max_delay_frames: 48_000,
                sample_rate: 48_000.0,
            },
            GeneratorOutputMode::Mono,
        )
    }

    fn measured_frequency(samples: &[f32], expected_hz: f64) -> f64 {
        let length = samples.len().min(32_768);
        let start = (samples.len() - length) / 2;
        let window: Vec<f64> = (0..length)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * index as f64 / (length - 1) as f64;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let magnitude = |frequency_hz: f64| {
            let omega = std::f64::consts::TAU * frequency_hz / 48_000.0;
            let mut real = 0.0;
            let mut imaginary = 0.0;
            for (index, sample) in samples[start..start + length].iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let phase = omega * (start + index) as f64;
                real += f64::from(*sample) * window[index] * phase.cos();
                imaginary -= f64::from(*sample) * window[index] * phase.sin();
            }
            real.hypot(imaginary)
        };
        let step = expected_hz * 0.04 / 400.0;
        let mut best = expected_hz * 0.98;
        let mut best_value = f64::NEG_INFINITY;
        for index in 0..=400 {
            #[allow(clippy::cast_precision_loss)]
            let frequency = expected_hz * 0.98 + step * f64::from(index);
            let value = magnitude(frequency);
            if value > best_value {
                best_value = value;
                best = frequency;
            }
        }
        let left = magnitude(best - step);
        let center = magnitude(best);
        let right = magnitude(best + step);
        let denominator = left - 2.0 * center + right;
        best + 0.5 * step * (left - right) / denominator
    }

    #[test]
    fn impulse_response_tracks_the_requested_pitch() {
        for (frequency_hz, damping) in [
            (110.0_f32, 0.5_f32),
            (440.0, 0.5),
            (2_000.0, 0.0),
            (6_000.0, 0.0),
            (10_000.0, 0.0),
        ] {
            let mut runtime = runtime();
            let mut buffer = vec![0.0; 96_000];
            buffer[0] = 1.0;
            runtime
                .process_mono(
                    span(frequency_hz),
                    span(50.0),
                    span(damping),
                    span(1.0),
                    &mut buffer,
                )
                .expect("resonator renders");
            let measured = measured_frequency(&buffer, f64::from(frequency_hz));
            let cents = 1_200.0 * (measured / f64::from(frequency_hz)).log2();
            assert!(
                cents.abs() < 1.0,
                "{frequency_hz} Hz measured at {measured} Hz ({cents} cents)"
            );
        }
    }

    #[test]
    fn sustained_overdrive_stays_bounded_and_centered() {
        let mut runtime = runtime();
        let mut buffer = vec![2.0; 48_000];
        runtime
            .process_mono(span(220.0), span(5.0), span(0.2), span(1.0), &mut buffer)
            .expect("overdriven resonator renders");
        let maximum = buffer
            .iter()
            .fold(0.0_f32, |value, sample| value.max(sample.abs()));
        #[allow(clippy::cast_precision_loss)]
        let mean = buffer[44_000..].iter().sum::<f32>() / 4_000.0;
        assert!(maximum < 2.1, "maximum {maximum}");
        assert!(mean.abs() < 1.0e-3, "dc offset {mean}");
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.19).sin() * 0.3)
            .collect();
        let frequency = ValueSpan::linear(120.0, 4_000.0);
        let decay = ValueSpan::linear(0.1, 2.0);
        let damping = ValueSpan::linear(0.0, 0.9);
        let mix = ValueSpan::linear(0.2, 1.0);
        let frames = input.len();

        let mut whole = input.clone();
        let mut whole_runtime = runtime();
        whole_runtime
            .process_mono(frequency, decay, damping, mix, &mut whole)
            .expect("whole block renders");

        for block_size in [1_usize, 16, 32, 128] {
            let mut split = input.clone();
            let mut split_runtime = runtime();
            let mut offset = 0;
            while offset < frames {
                let end = (offset + block_size).min(frames);
                split_runtime
                    .process_mono(
                        subspan(frequency, offset, end, frames),
                        subspan(decay, offset, end, frames),
                        subspan(damping, offset, end, frames),
                        subspan(mix, offset, end, frames),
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
            .process_mono(frequency, decay, damping, mix, &mut repeated)
            .expect("reset block renders");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }

    fn subspan(span: ValueSpan, offset: usize, end: usize, frames: usize) -> ValueSpan {
        ValueSpan::linear(span.value_at(offset, frames), span.value_at(end, frames))
    }
}
