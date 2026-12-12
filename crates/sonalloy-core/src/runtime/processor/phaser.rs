use crate::compiler::CompiledPhaserProcessor;
use crate::process::ProcessError;

use super::super::dsp::flush_denormal;
use super::modulation_fx::{ModulationFxSpans, StereoLfo, dry_wet};

const MAX_PHASER_STAGES: usize = 8;

/// Cascade of first-order TPT all-pass stages with a feedback path for one channel.
#[derive(Clone, Copy, Default)]
struct PhaserChannel {
    stages: [f32; MAX_PHASER_STAGES],
    feedback: f32,
}

impl PhaserChannel {
    fn process(&mut self, input: f32, gains: &[f32], feedback: f32) -> f32 {
        let mut value = input + feedback * self.feedback.tanh();
        self.feedback = flush_denormal(value);
        for (state, gain) in self.stages.iter_mut().zip(gains) {
            let v = (value - *state) * gain;
            let low = v + *state;
            *state = flush_denormal(low + v);
            value = 2.0 * low - value;
        }
        value
    }
}

pub(crate) struct PhaserRuntime {
    sample_rate: f32,
    stages: usize,
    center_hz: f32,
    sweep_octaves: f32,
    spreads: [f32; MAX_PHASER_STAGES],
    left: PhaserChannel,
    right: PhaserChannel,
    lfo: StereoLfo,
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
                2.0_f32.powf(0.15 * position)
            }),
            left: PhaserChannel::default(),
            right: PhaserChannel::default(),
            lfo: StereoLfo::new(compiled.sample_rate),
        }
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
        let mut left_gains = [0.0; MAX_PHASER_STAGES];
        let mut right_gains = [0.0; MAX_PHASER_STAGES];
        for index in 0..frames {
            let controls = spans.at(index, frames);
            let (left_lfo, right_lfo) = self.lfo.values(0.0, controls.width);
            self.stage_gains(left_lfo, controls.depth, &mut left_gains[..self.stages])?;
            self.stage_gains(right_lfo, controls.depth, &mut right_gains[..self.stages])?;
            let input_left = left[index];
            let input_right = right[index];
            let wet_left =
                self.left
                    .process(input_left, &left_gains[..self.stages], controls.feedback);
            let wet_right =
                self.right
                    .process(input_right, &right_gains[..self.stages], controls.feedback);
            left[index] = ProcessError::finite(dry_wet(input_left, wet_left, controls.mix))?;
            right[index] = ProcessError::finite(dry_wet(input_right, wet_right, controls.mix))?;
            self.lfo.advance(controls.rate_hz);
        }
        Ok(())
    }

    /// One-pole all-pass gain of every active stage for the current sweep position.
    fn stage_gains(&self, lfo: f32, depth: f32, gains: &mut [f32]) -> Result<(), ProcessError> {
        let maximum = self.sample_rate * 0.45;
        let base_frequency = ProcessError::finite(
            self.center_hz * 2.0_f32.powf((self.sweep_octaves * 0.5) * depth * lfo),
        )?
        .clamp(20.0, maximum);
        for (gain, spread) in gains.iter_mut().zip(&self.spreads) {
            let frequency = (base_frequency * spread).clamp(20.0, maximum);
            let g = (std::f32::consts::PI * frequency / self.sample_rate).tan();
            *gain = g / (1.0 + g);
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left = PhaserChannel::default();
        self.right = PhaserChannel::default();
        self.lfo.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::super::modulation_fx::ModulationFxSpans;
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
                ModulationFxSpans {
                    rate_hz: span(rate),
                    depth: span(depth),
                    feedback: span(feedback),
                    width: span(0.5),
                    mix: span(mix),
                },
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
