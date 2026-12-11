use crate::compiler::CompiledPhaserProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::ValueSpan;
use super::biquad::flush_denormal;

#[derive(Clone, Copy, Default)]
struct TptAllPassState {
    s: f32,
}

pub(crate) struct PhaserRuntime {
    sample_rate: f32,
    stages: usize,
    center_hz: f32,
    sweep_octaves: f32,
    spreads: [f32; 8],
    left: [TptAllPassState; 8],
    right: [TptAllPassState; 8],
    left_feedback: f32,
    right_feedback: f32,
    phase: f32,
}

impl PhaserRuntime {
    pub(crate) fn new(compiled: &CompiledPhaserProcessor) -> Self {
        let stages = usize::from(compiled.stages);
        Self {
            sample_rate: compiled.sample_rate,
            stages,
            center_hz: compiled.center_hz,
            sweep_octaves: compiled.sweep_octaves,
            spreads: std::array::from_fn(|index| {
                #[allow(clippy::cast_precision_loss)]
                let position = index as f32 - 0.5 * (stages as f32 - 1.0);
                stage_spread(position)
            }),
            left: [TptAllPassState::default(); 8],
            right: [TptAllPassState::default(); 8],
            left_feedback: 0.0,
            right_feedback: 0.0,
            phase: 0.0,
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
        for index in 0..left.len() {
            let rate = rate_hz.value_at(index, left.len());
            let depth = depth.value_at(index, left.len());
            let feedback = feedback.value_at(index, left.len()).clamp(-0.9, 0.9);
            let width = width.value_at(index, left.len());
            let mix = mix.value_at(index, left.len());
            if ![rate, depth, feedback, width, mix]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(non_finite());
            }
            let left_lfo = (std::f32::consts::TAU * self.phase).sin();
            let right_lfo = (std::f32::consts::TAU * (self.phase + 0.5 * width)).sin();
            let left_frequency = self.base_frequency(left_lfo, depth)?;
            let right_frequency = self.base_frequency(right_lfo, depth)?;
            let input_left = left[index];
            let input_right = right[index];
            let wet_left = self.process_channel(false, input_left, left_frequency, feedback)?;
            let wet_right = self.process_channel(true, input_right, right_frequency, feedback)?;
            left[index] = input_left * (1.0 - mix) + wet_left * mix;
            right[index] = input_right * (1.0 - mix) + wet_right * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            self.phase = (self.phase + rate / self.sample_rate).fract();
        }
        Ok(())
    }

    fn base_frequency(&self, lfo: f32, depth: f32) -> Result<f32, ProcessError> {
        let frequency = self.center_hz * 2.0_f32.powf((self.sweep_octaves * 0.5) * depth * lfo);
        if !frequency.is_finite() {
            return Err(non_finite());
        }
        Ok(frequency.clamp(20.0, self.sample_rate * 0.45))
    }

    fn process_channel(
        &mut self,
        right_channel: bool,
        input: f32,
        base_frequency: f32,
        feedback: f32,
    ) -> Result<f32, ProcessError> {
        let (states, feedback_state) = if right_channel {
            (&mut self.right, &mut self.right_feedback)
        } else {
            (&mut self.left, &mut self.left_feedback)
        };
        let mut value = input + feedback * feedback_state.tanh();
        *feedback_state = flush_denormal(value);
        for (stage, state) in states.iter_mut().enumerate().take(self.stages) {
            let frequency =
                (base_frequency * self.spreads[stage]).clamp(20.0, self.sample_rate * 0.45);
            let g = (std::f32::consts::PI * frequency / self.sample_rate).tan();
            let gain = g / (1.0 + g);
            let v = (value - state.s) * gain;
            let low = v + state.s;
            state.s = flush_denormal(low + v);
            value = 2.0 * low - value;
        }
        if value.is_finite() {
            Ok(value)
        } else {
            Err(non_finite())
        }
    }

    pub(crate) fn reset(&mut self) {
        self.left = [TptAllPassState::default(); 8];
        self.right = [TptAllPassState::default(); 8];
        self.left_feedback = 0.0;
        self.right_feedback = 0.0;
        self.phase = 0.0;
    }
}

fn stage_spread(position: f32) -> f32 {
    // Evaluated at construction time; `position` is bounded by the stage count.
    2.0_f32.powf(0.15 * position)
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
    use super::PhaserRuntime;
    use crate::compiler::{CompiledPhaserParameters, CompiledPhaserProcessor};
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    fn compiled(stages: u8, center_hz: f32, sweep_octaves: f32) -> CompiledPhaserProcessor {
        CompiledPhaserProcessor {
            stages,
            center_hz,
            sweep_octaves,
            sample_rate: 48_000.0,
            parameters: CompiledPhaserParameters {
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
        runtime: &mut PhaserRuntime,
        left: &mut [f32],
        right: &mut [f32],
        rate: f32,
        depth: f32,
        feedback: f32,
        mix: f32,
    ) {
        runtime
            .process(
                span(rate),
                span(depth),
                span(feedback),
                span(0.5),
                span(mix),
                left,
                right,
            )
            .expect("phaser processes");
    }

    fn sine(frequency: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                phase.sin() * 0.25
            })
            .collect()
    }

    #[test]
    fn high_sweep_stays_finite_without_large_sample_steps() {
        let mut runtime = PhaserRuntime::new(&compiled(8, 5_000.0, 6.0));
        let mut left = sine(440.0, 16_384);
        let mut right = sine(660.0, 16_384);
        render(&mut runtime, &mut left, &mut right, 8.0, 1.0, 0.6, 1.0);
        assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));
        let maximum = left[2_048..]
            .windows(2)
            .chain(right[2_048..].windows(2))
            .map(|window| (window[1] - window[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(maximum < 0.5, "maximum sample step {maximum}");
    }

    #[test]
    fn stage_spread_forms_multiple_notches() {
        let mut minima = 0;
        let mut response = Vec::new();
        for step in 0..64 {
            #[allow(clippy::cast_precision_loss)]
            let frequency = 100.0 * 2.0_f32.powf(step as f32 * (100.0_f32.log2()) / 63.0);
            let mut runtime = PhaserRuntime::new(&compiled(8, 1_000.0, 0.0));
            let mut left = sine(frequency, 8_192);
            let mut right = left.clone();
            render(&mut runtime, &mut left, &mut right, 0.1, 0.0, 0.0, 0.5);
            response.push(
                (left[4_096..]
                    .iter()
                    .map(|sample| sample * sample)
                    .sum::<f32>()
                    / 4_096.0)
                    .sqrt(),
            );
        }
        for index in 1..response.len() - 1 {
            if response[index] < response[index - 1] && response[index] < response[index + 1] {
                minima += 1;
            }
        }
        assert!(minima >= 2, "notch count {minima}");
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime = PhaserRuntime::new(&compiled(6, 900.0, 3.0));
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        render(&mut runtime, &mut left, &mut right, 0.3, 0.8, 0.4, 0.7);
        let allocations = crate::test_allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, 0.3, 0.8, 0.4, 0.7);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let mut whole = PhaserRuntime::new(&compiled(6, 900.0, 3.0));
        let mut whole_left = sine(440.0, 2_048);
        let mut whole_right = sine(660.0, 2_048);
        render(
            &mut whole,
            &mut whole_left,
            &mut whole_right,
            0.3,
            0.8,
            0.4,
            0.7,
        );

        for chunk in [1, 17, 32, 256] {
            let mut split = PhaserRuntime::new(&compiled(6, 900.0, 3.0));
            let mut split_left = sine(440.0, 2_048);
            let mut split_right = sine(660.0, 2_048);
            for (left, right) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
            {
                render(&mut split, left, right, 0.3, 0.8, 0.4, 0.7);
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
        render(
            &mut whole,
            &mut reset_left,
            &mut reset_right,
            0.3,
            0.8,
            0.4,
            0.7,
        );
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }
}
