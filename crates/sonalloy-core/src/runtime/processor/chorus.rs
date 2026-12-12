use crate::compiler::CompiledChorusProcessor;
use crate::process::ProcessError;

use super::super::dsp::{BiquadCoefficients, BiquadState, OnePoleState, one_pole_coeff};
use super::super::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader,
};
use super::modulation_fx::{ModulationFxSpans, StereoLfo, dry_wet};

const CHORUS_TAPS: usize = 3;
const TAP_PHASE_OFFSETS: [f32; CHORUS_TAPS] = [0.0, 1.0 / 3.0, 2.0 / 3.0];
const TAP_DELAY_RATIOS: [f32; CHORUS_TAPS] = [0.85, 1.0, 1.15];
const TAP_GAIN: f32 = 0.577_350_26;
const TAP_DEPTH: f32 = 0.45;
const WET_HPF_HZ: f32 = 120.0;
const WET_LPF_HZ: f32 = 6_500.0;

pub(crate) struct ChorusRuntime {
    delay_frames: f32,
    left: FractionalDelayLine,
    right: FractionalDelayLine,
    left_readers: [FractionalDelayReader; CHORUS_TAPS],
    right_readers: [FractionalDelayReader; CHORUS_TAPS],
    lfo: StereoLfo,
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
            delay_frames: compiled.delay_frames,
            left: FractionalDelayLine::new(compiled.max_delay_frames),
            right: FractionalDelayLine::new(compiled.max_delay_frames),
            left_readers: [FractionalDelayReader::new(DelayInterpolationMode::Thiran1);
                CHORUS_TAPS],
            right_readers: [FractionalDelayReader::new(DelayInterpolationMode::Thiran1);
                CHORUS_TAPS],
            lfo: StereoLfo::new(compiled.sample_rate),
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

    pub(crate) fn process(
        &mut self,
        spans: ModulationFxSpans,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let frames = left.len();
        for index in 0..frames {
            let controls = spans.at(index, frames);
            let input_left = left[index];
            let input_right = right[index];
            let mut wet_left = 0.0;
            let mut wet_right = 0.0;
            for tap in 0..CHORUS_TAPS {
                let (left_lfo, right_lfo) = self.lfo.values(TAP_PHASE_OFFSETS[tap], controls.width);
                let left_delay = (self.delay_frames
                    * (TAP_DELAY_RATIOS[tap] + TAP_DEPTH * controls.depth * left_lfo))
                    .max(2.0);
                let right_delay = (self.delay_frames
                    * (TAP_DELAY_RATIOS[tap] + TAP_DEPTH * controls.depth * right_lfo))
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
            self.left
                .write(input_left + (filtered_left * controls.feedback).tanh())?;
            self.right
                .write(input_right + (filtered_right * controls.feedback).tanh())?;
            left[index] = ProcessError::finite(dry_wet(input_left, filtered_left, controls.mix))?;
            right[index] =
                ProcessError::finite(dry_wet(input_right, filtered_right, controls.mix))?;
            self.lfo.advance(controls.rate_hz);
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
        self.lfo.reset();
        self.high_pass_left.reset();
        self.high_pass_right.reset();
        self.low_pass_left.reset();
        self.low_pass_right.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::super::modulation_fx::ModulationFxSpans;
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
                ModulationFxSpans {
                    rate_hz: span(0.4),
                    depth: span(depth),
                    feedback: span(feedback),
                    width: span(0.5),
                    mix: span(mix),
                },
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
