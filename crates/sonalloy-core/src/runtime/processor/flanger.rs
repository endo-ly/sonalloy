use crate::compiler::CompiledFlangerProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader,
};
use super::ValueSpan;
use super::biquad::{OnePoleState, one_pole_coeff};

const MINIMUM_DELAY_FRAMES: f32 = 3.0;
const FEEDBACK_LOW_PASS_HZ: f32 = 8_000.0;
const FEEDBACK_HIGH_PASS_HZ: f32 = 60.0;

pub(crate) struct FlangerRuntime {
    sample_rate: f32,
    delay_frames: f32,
    through_zero: bool,
    dry_delay_frames: usize,
    left: FractionalDelayLine,
    right: FractionalDelayLine,
    left_reader: FractionalDelayReader,
    right_reader: FractionalDelayReader,
    dry_left: Vec<f32>,
    dry_right: Vec<f32>,
    dry_position: usize,
    phase: f32,
    feedback_low_pass_left: OnePoleState,
    feedback_low_pass_right: OnePoleState,
    feedback_high_pass_left: OnePoleState,
    feedback_high_pass_right: OnePoleState,
    low_pass_coeff: f32,
    high_pass_coeff: f32,
}

impl FlangerRuntime {
    pub(crate) fn new(compiled: &CompiledFlangerProcessor) -> Self {
        Self {
            sample_rate: compiled.sample_rate,
            delay_frames: compiled.delay_frames,
            through_zero: compiled.through_zero,
            dry_delay_frames: compiled.dry_delay_frames,
            left: FractionalDelayLine::new(compiled.max_delay_frames),
            right: FractionalDelayLine::new(compiled.max_delay_frames),
            left_reader: FractionalDelayReader::new(DelayInterpolationMode::Thiran2),
            right_reader: FractionalDelayReader::new(DelayInterpolationMode::Thiran2),
            dry_left: vec![0.0; compiled.dry_delay_frames.max(1)],
            dry_right: vec![0.0; compiled.dry_delay_frames.max(1)],
            dry_position: 0,
            phase: 0.0,
            feedback_low_pass_left: OnePoleState::default(),
            feedback_low_pass_right: OnePoleState::default(),
            feedback_high_pass_left: OnePoleState::default(),
            feedback_high_pass_right: OnePoleState::default(),
            low_pass_coeff: one_pole_coeff(FEEDBACK_LOW_PASS_HZ, compiled.sample_rate),
            high_pass_coeff: one_pole_coeff(FEEDBACK_HIGH_PASS_HZ, compiled.sample_rate),
        }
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
        if self.through_zero {
            self.process_through_zero(rate_hz, depth, feedback, width, mix, left, right)
        } else {
            self.process_positive_delay(rate_hz, depth, feedback, width, mix, left, right)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_positive_delay(
        &mut self,
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        for index in 0..left.len() {
            let (rate, depth, feedback, width, mix) =
                Self::values(index, left.len(), rate_hz, depth, feedback, width, mix)?;
            let input_left = left[index];
            let input_right = right[index];
            let left_lfo = (std::f32::consts::TAU * self.phase).sin();
            let right_lfo = (std::f32::consts::TAU * (self.phase + 0.5 * width)).sin();
            let left_delay =
                (self.delay_frames * (1.0 + 0.95 * depth * left_lfo)).max(MINIMUM_DELAY_FRAMES);
            let right_delay =
                (self.delay_frames * (1.0 + 0.95 * depth * right_lfo)).max(MINIMUM_DELAY_FRAMES);
            let delayed_left = self.left.read_with(&mut self.left_reader, left_delay)?;
            let delayed_right = self.right.read_with(&mut self.right_reader, right_delay)?;
            self.write_feedback(
                input_left,
                input_right,
                delayed_left,
                delayed_right,
                feedback,
            )?;
            left[index] = input_left * (1.0 - mix) + delayed_left * mix;
            right[index] = input_right * (1.0 - mix) + delayed_right * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            self.phase = (self.phase + rate / self.sample_rate).fract();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn process_through_zero(
        &mut self,
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        let dry_delay_frames = self.dry_delay_frames;
        #[allow(clippy::cast_precision_loss)]
        let dry_delay = dry_delay_frames as f32;
        let excursion = (dry_delay - MINIMUM_DELAY_FRAMES).max(0.0);
        for index in 0..left.len() {
            let (rate, depth, feedback, width, mix) =
                Self::values(index, left.len(), rate_hz, depth, feedback, width, mix)?;
            let input_left = left[index];
            let input_right = right[index];
            let left_lfo = (std::f32::consts::TAU * self.phase).sin();
            let right_lfo = (std::f32::consts::TAU * (self.phase + 0.5 * width)).sin();
            let left_delay = dry_delay + excursion * depth * left_lfo;
            let right_delay = dry_delay + excursion * depth * right_lfo;
            let delayed_left = self.left.read_with(&mut self.left_reader, left_delay)?;
            let delayed_right = self.right.read_with(&mut self.right_reader, right_delay)?;
            let dry_left = self.dry_left[self.dry_position];
            let dry_right = self.dry_right[self.dry_position];
            self.dry_left[self.dry_position] = input_left;
            self.dry_right[self.dry_position] = input_right;
            self.dry_position = (self.dry_position + 1) % self.dry_left.len();
            self.write_feedback(
                input_left,
                input_right,
                delayed_left,
                delayed_right,
                feedback,
            )?;
            left[index] = dry_left * (1.0 - mix) + delayed_left * mix;
            right[index] = dry_right * (1.0 - mix) + delayed_right * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            self.phase = (self.phase + rate / self.sample_rate).fract();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn values(
        index: usize,
        length: usize,
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
    ) -> Result<(f32, f32, f32, f32, f32), ProcessError> {
        let rate = rate_hz.value_at(index, length);
        let depth = depth.value_at(index, length);
        let feedback = feedback.value_at(index, length).clamp(-0.95, 0.95);
        let width = width.value_at(index, length);
        let mix = mix.value_at(index, length);
        if ![rate, depth, feedback, width, mix]
            .into_iter()
            .all(f32::is_finite)
        {
            return Err(non_finite());
        }
        Ok((rate, depth, feedback, width, mix))
    }

    fn write_feedback(
        &mut self,
        input_left: f32,
        input_right: f32,
        delayed_left: f32,
        delayed_right: f32,
        feedback: f32,
    ) -> Result<(), ProcessError> {
        let low_left = self
            .feedback_low_pass_left
            .process_lp(delayed_left, self.low_pass_coeff);
        let low_right = self
            .feedback_low_pass_right
            .process_lp(delayed_right, self.low_pass_coeff);
        let shaped_left = self
            .feedback_high_pass_left
            .process_hp(low_left, self.high_pass_coeff);
        let shaped_right = self
            .feedback_high_pass_right
            .process_hp(low_right, self.high_pass_coeff);
        self.left
            .write(input_left + feedback * shaped_left.tanh())?;
        self.right
            .write(input_right + feedback * shaped_right.tanh())?;
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.left_reader.reset();
        self.right_reader.reset();
        self.dry_left.fill(0.0);
        self.dry_right.fill(0.0);
        self.dry_position = 0;
        self.phase = 0.0;
        self.feedback_low_pass_left.reset();
        self.feedback_low_pass_right.reset();
        self.feedback_high_pass_left.reset();
        self.feedback_high_pass_right.reset();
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
    use super::FlangerRuntime;
    use crate::compiler::tests::{context, definition};
    use crate::compiler::{
        CompiledFlangerProcessor, CompiledModulationDelayParameters, compile_instrument,
    };
    use crate::definition::{FlangerProcessorDefinition, ProcessorDefinition};
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    fn compiled(through_zero: bool) -> CompiledFlangerProcessor {
        let dry_delay_frames = if through_zero { 48 } else { 0 };
        CompiledFlangerProcessor {
            delay_frames: 48.0,
            max_delay_frames: 128,
            sample_rate: 48_000.0,
            through_zero,
            dry_delay_frames,
            latency_frames: dry_delay_frames,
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
        runtime: &mut FlangerRuntime,
        left: &mut [f32],
        right: &mut [f32],
        depth: f32,
        feedback: f32,
        mix: f32,
    ) {
        runtime
            .process(
                span(1.0),
                span(depth),
                span(feedback),
                span(0.5),
                span(mix),
                left,
                right,
            )
            .expect("flanger processes");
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
    fn through_zero_crossing_forms_a_deep_notch() {
        let mut runtime = FlangerRuntime::new(&compiled(true));
        let mut left = sine(1_000.0, 48_000);
        let mut right = left.clone();
        render(&mut runtime, &mut left, &mut right, 1.0, 0.0, 0.5);
        let minimum = left[4_800..]
            .chunks_exact(64)
            .map(|window| {
                #[allow(clippy::cast_precision_loss)]
                {
                    (window.iter().map(|sample| sample * sample).sum::<f32>() / window.len() as f32)
                        .sqrt()
                }
            })
            .fold(f32::INFINITY, f32::min);
        assert!(minimum < 0.05, "minimum window RMS {minimum}");
    }

    #[test]
    fn feedback_polarity_changes_the_rendered_signal() {
        let input: Vec<f32> = (0..8_192)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 317.0 * index as f32 / 48_000.0;
                (phase.sin() * 0.5) + 0.25
            })
            .collect();
        let mut outputs = Vec::new();
        for feedback in [0.8_f32, -0.8] {
            let mut runtime = FlangerRuntime::new(&compiled(false));
            let mut left = input.clone();
            let mut right = input.clone();
            render(&mut runtime, &mut left, &mut right, 0.8, feedback, 0.7);
            outputs.push(left);
        }
        let maximum = outputs[0]
            .iter()
            .zip(&outputs[1])
            .map(|(positive, negative)| (positive - negative).abs())
            .fold(0.0_f32, f32::max);
        assert!(maximum > 1.0e-3, "maximum difference {maximum}");
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let mut whole = FlangerRuntime::new(&compiled(true));
        let mut whole_left = sine(440.0, 2_048);
        let mut whole_right = sine(660.0, 2_048);
        render(&mut whole, &mut whole_left, &mut whole_right, 0.7, 0.4, 0.6);

        for chunk in [1, 17, 32, 256] {
            let mut split = FlangerRuntime::new(&compiled(true));
            let mut split_left = sine(440.0, 2_048);
            let mut split_right = sine(660.0, 2_048);
            for (left, right) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
            {
                render(&mut split, left, right, 0.7, 0.4, 0.6);
            }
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
    fn realtime_processing_does_not_allocate() {
        let mut runtime = FlangerRuntime::new(&compiled(true));
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        render(&mut runtime, &mut left, &mut right, 0.7, 0.4, 0.6);
        let allocations = crate::test_allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, 0.7, 0.4, 0.6);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn through_zero_reports_its_dry_delay_as_latency() {
        for (through_zero, expected) in [(false, 0_usize), (true, 96)] {
            let mut source = definition();
            source.global_processors.push(ProcessorDefinition::Flanger(
                FlangerProcessorDefinition {
                    id: "flange".to_owned(),
                    delay_ms: 2.0,
                    rate_hz: 0.2,
                    depth: 0.5,
                    feedback: 0.0,
                    width: 0.5,
                    through_zero,
                    mix: 0.5,
                },
            ));
            let compiled = compile_instrument(&source, &context())
                .instrument
                .expect("flanger compiles");
            assert_eq!(
                compiled.global_processors[0]
                    .processor
                    .intrinsic_latency_frames(),
                expected
            );
        }
    }
}
