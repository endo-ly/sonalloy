use crate::compiler::CompiledChorusProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader,
};
use super::ValueSpan;
use super::biquad::{BiquadCoefficients, BiquadState, OnePoleState, one_pole_coeff};

const CHORUS_TAPS: usize = 3;
const TAP_PHASE_OFFSETS: [f32; CHORUS_TAPS] = [0.0, 1.0 / 3.0, 2.0 / 3.0];
const TAP_DELAY_RATIOS: [f32; CHORUS_TAPS] = [0.85, 1.0, 1.15];
const TAP_GAIN: f32 = 0.577_350_26;
const TAP_DEPTH: f32 = 0.45;
const WET_HPF_HZ: f32 = 120.0;
const WET_LPF_HZ: f32 = 6_500.0;

pub(crate) struct ChorusRuntime {
    sample_rate: f32,
    delay_frames: f32,
    left: FractionalDelayLine,
    right: FractionalDelayLine,
    left_readers: [FractionalDelayReader; CHORUS_TAPS],
    right_readers: [FractionalDelayReader; CHORUS_TAPS],
    phase: f32,
    high_pass_left: OnePoleState,
    high_pass_right: OnePoleState,
    high_pass_coeff: f32,
    low_pass_left: BiquadState,
    low_pass_right: BiquadState,
    low_pass_coeff: BiquadCoefficients,
}

impl ChorusRuntime {
    pub(crate) fn new(compiled: &CompiledChorusProcessor) -> Result<Self, ProcessError> {
        Ok(Self {
            sample_rate: compiled.sample_rate,
            delay_frames: compiled.delay_frames,
            left: FractionalDelayLine::new(compiled.max_delay_frames),
            right: FractionalDelayLine::new(compiled.max_delay_frames),
            left_readers: [FractionalDelayReader::new(DelayInterpolationMode::Thiran1);
                CHORUS_TAPS],
            right_readers: [FractionalDelayReader::new(DelayInterpolationMode::Thiran1);
                CHORUS_TAPS],
            phase: 0.0,
            high_pass_left: OnePoleState::default(),
            high_pass_right: OnePoleState::default(),
            high_pass_coeff: one_pole_coeff(WET_HPF_HZ, compiled.sample_rate),
            low_pass_left: BiquadState::default(),
            low_pass_right: BiquadState::default(),
            low_pass_coeff: BiquadCoefficients::low_pass(
                compiled.sample_rate,
                WET_LPF_HZ,
                std::f32::consts::FRAC_1_SQRT_2,
            )?,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process(
        &mut self,
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let rate = rate_hz.value_at(index, left.len());
            let depth = depth.value_at(index, left.len());
            let feedback = feedback.value_at(index, left.len()).clamp(0.0, 0.85);
            let width = width.value_at(index, left.len());
            let mix = mix.value_at(index, left.len());
            if ![rate, depth, feedback, width, mix]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(non_finite());
            }
            let input_left = left[index];
            let input_right = right[index];
            let mut wet_left = 0.0;
            let mut wet_right = 0.0;
            for tap in 0..CHORUS_TAPS {
                let left_phase = self.phase + TAP_PHASE_OFFSETS[tap];
                let right_phase = left_phase + 0.5 * width;
                let left_lfo = (std::f32::consts::TAU * left_phase).sin();
                let right_lfo = (std::f32::consts::TAU * right_phase).sin();
                let left_delay = (self.delay_frames
                    * (TAP_DELAY_RATIOS[tap] + TAP_DEPTH * depth * left_lfo))
                    .max(2.0);
                let right_delay = (self.delay_frames
                    * (TAP_DELAY_RATIOS[tap] + TAP_DEPTH * depth * right_lfo))
                    .max(2.0);
                wet_left += self
                    .left
                    .read_with(&mut self.left_readers[tap], left_delay)?;
                wet_right += self
                    .right
                    .read_with(&mut self.right_readers[tap], right_delay)?;
            }
            wet_left *= TAP_GAIN;
            wet_right *= TAP_GAIN;
            let high_passed_left = self
                .high_pass_left
                .process_hp(wet_left, self.high_pass_coeff);
            let high_passed_right = self
                .high_pass_right
                .process_hp(wet_right, self.high_pass_coeff);
            let filtered_left = self
                .low_pass_left
                .process(self.low_pass_coeff, high_passed_left)?;
            let filtered_right = self
                .low_pass_right
                .process(self.low_pass_coeff, high_passed_right)?;
            let feedback_left = (filtered_left * feedback).tanh();
            let feedback_right = (filtered_right * feedback).tanh();
            self.left.write(input_left + feedback_left)?;
            self.right.write(input_right + feedback_right)?;
            left[index] = input_left * (1.0 - mix) + filtered_left * mix;
            right[index] = input_right * (1.0 - mix) + filtered_right * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            self.phase = (self.phase + rate / self.sample_rate).fract();
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        for reader in &mut self.left_readers {
            reader.reset();
        }
        for reader in &mut self.right_readers {
            reader.reset();
        }
        self.phase = 0.0;
        self.high_pass_left.reset();
        self.high_pass_right.reset();
        self.low_pass_left.reset();
        self.low_pass_right.reset();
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
    use super::ChorusRuntime;
    use crate::compiler::{CompiledChorusProcessor, CompiledModulationDelayParameters};
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    fn compiled() -> CompiledChorusProcessor {
        CompiledChorusProcessor {
            delay_frames: 480.0,
            max_delay_frames: 800,
            sample_rate: 48_000.0,
            parameters: CompiledModulationDelayParameters {
                rate_hz: ParameterHandle::new(0),
                depth: ParameterHandle::new(1),
                feedback: ParameterHandle::new(2),
                width: ParameterHandle::new(3),
                mix: ParameterHandle::new(4),
            },
        }
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn render(
        runtime: &mut ChorusRuntime,
        left: &mut [f32],
        right: &mut [f32],
        depth: f32,
        feedback: f32,
        mix: f32,
    ) {
        runtime
            .process(
                span(0.4),
                span(depth),
                span(feedback),
                span(0.5),
                span(mix),
                left,
                right,
            )
            .expect("chorus processes");
    }

    fn render_chunked(
        runtime: &mut ChorusRuntime,
        left: &mut [f32],
        right: &mut [f32],
        chunk: usize,
    ) {
        for (left, right) in left.chunks_mut(chunk).zip(right.chunks_mut(chunk)) {
            render(runtime, left, right, 0.7, 0.4, 0.6);
        }
    }

    fn sine(frequency: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                phase.sin()
            })
            .collect()
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let mut whole = ChorusRuntime::new(&compiled()).expect("chorus prepares");
        let mut whole_left = sine(440.0, 2_048);
        let mut whole_right = sine(660.0, 2_048);
        render(&mut whole, &mut whole_left, &mut whole_right, 0.7, 0.4, 0.6);

        for chunk in [1, 17, 32, 256] {
            let mut split = ChorusRuntime::new(&compiled()).expect("chorus prepares");
            let mut split_left = sine(440.0, 2_048);
            let mut split_right = sine(660.0, 2_048);
            render_chunked(&mut split, &mut split_left, &mut split_right, chunk);
            assert!(
                whole_left
                    .iter()
                    .zip(&split_left)
                    .chain(whole_right.iter().zip(&split_right))
                    .all(|(whole, split)| (whole - split).abs() < 1.0e-6),
                "chunk {chunk} differs"
            );
        }

        whole.reset();
        let mut reset_left = sine(440.0, 2_048);
        let mut reset_right = sine(660.0, 2_048);
        render(&mut whole, &mut reset_left, &mut reset_right, 0.7, 0.4, 0.6);
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }

    #[test]
    fn wet_path_attenuates_both_band_edges() {
        let mut levels = Vec::new();
        for frequency in [20.0_f32, 1_000.0, 12_000.0] {
            let mut runtime = ChorusRuntime::new(&compiled()).expect("chorus prepares");
            let mut left = sine(frequency, 48_000);
            let mut right = left.clone();
            render(&mut runtime, &mut left, &mut right, 0.0, 0.0, 1.0);
            let energy = left[24_000..]
                .iter()
                .map(|sample| sample * sample)
                .sum::<f32>();
            levels.push(energy);
        }
        assert!(levels[0] < levels[1] * 0.25, "levels {levels:?}");
        assert!(levels[2] < levels[1] * 0.5, "levels {levels:?}");
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime = ChorusRuntime::new(&compiled()).expect("chorus prepares");
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        render(&mut runtime, &mut left, &mut right, 0.7, 0.4, 0.6);
        let allocations = crate::test_allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, 0.7, 0.4, 0.6);
        });
        assert_eq!(allocations, 0);
    }
}
