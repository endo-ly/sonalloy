use crate::compiler::CompiledTransientShaperProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::ValueSpan;

const DETECTOR_FLOOR_LINEAR: f32 = 1.584_893_2e-5;
const DETECTOR_FLOOR_DB: f32 = -96.0;
const DIFF_SCALE_DB: f32 = 12.0;
const MAX_SHAPING_GAIN_DB: f32 = 12.0;
const FLOOR_TAPER_LOW_DB: f32 = -72.0;
const FLOOR_TAPER_HIGH_DB: f32 = -60.0;
const MAX_SHAPING_GAIN_LIMIT: f32 = 24.0;

pub(crate) struct TransientShaperRuntime {
    fast_db: f32,
    slow_db: f32,
    smoothed_gain_db: f32,
    fast_attack_coeff: f32,
    fast_release_coeff: f32,
    slow_attack_coeff: f32,
    slow_release_coeff: f32,
    gain_smooth_coeff: f32,
}

impl TransientShaperRuntime {
    pub(crate) fn new(compiled: &CompiledTransientShaperProcessor) -> Self {
        Self {
            fast_db: DETECTOR_FLOOR_DB,
            slow_db: DETECTOR_FLOOR_DB,
            smoothed_gain_db: 0.0,
            fast_attack_coeff: compiled.fast_attack_coeff,
            fast_release_coeff: compiled.fast_release_coeff,
            slow_attack_coeff: compiled.slow_attack_coeff,
            slow_release_coeff: compiled.slow_release_coeff,
            gain_smooth_coeff: compiled.gain_smooth_coeff,
        }
    }

    pub(crate) fn process(
        &mut self,
        attack: ValueSpan,
        sustain: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let frames = left.len();
        for index in 0..frames {
            let attack_value = attack.value_at(index, frames);
            let sustain_value = sustain.value_at(index, frames);
            let mix_value = mix.value_at(index, frames);
            let input_level = left[index]
                .abs()
                .max(right[index].abs())
                .max(DETECTOR_FLOOR_LINEAR);
            if !input_level.is_finite()
                || !attack_value.is_finite()
                || !sustain_value.is_finite()
                || !mix_value.is_finite()
            {
                return Err(non_finite());
            }
            let input_db = 20.0 * input_level.log10();
            self.fast_db = envelope_db(
                self.fast_db,
                input_db,
                self.fast_attack_coeff,
                self.fast_release_coeff,
            );
            self.slow_db = envelope_db(
                self.slow_db,
                input_db,
                self.slow_attack_coeff,
                self.slow_release_coeff,
            );
            let diff_db = self.fast_db - self.slow_db;
            let transient = (diff_db.max(0.0) / DIFF_SCALE_DB).clamp(0.0, 1.0);
            let sustain_component = ((-diff_db).max(0.0) / DIFF_SCALE_DB).clamp(0.0, 1.0);
            let activity_db = self.fast_db.max(self.slow_db);
            let taper = ((activity_db - FLOOR_TAPER_LOW_DB)
                / (FLOOR_TAPER_HIGH_DB - FLOOR_TAPER_LOW_DB))
                .clamp(0.0, 1.0);
            let floor_weight = taper * taper * (3.0 - 2.0 * taper);
            let shaping_db = attack_value * transient * MAX_SHAPING_GAIN_DB
                + sustain_value * sustain_component * MAX_SHAPING_GAIN_DB;
            let target_gain_db =
                floor_weight * shaping_db.clamp(-MAX_SHAPING_GAIN_LIMIT, MAX_SHAPING_GAIN_LIMIT);
            self.smoothed_gain_db =
                target_gain_db + self.gain_smooth_coeff * (self.smoothed_gain_db - target_gain_db);
            let gain = 10.0_f32.powf(self.smoothed_gain_db / 20.0);
            let dry_left = left[index];
            let dry_right = right[index];
            left[index] = dry_left * (1.0 - mix_value) + dry_left * gain * mix_value;
            right[index] = dry_right * (1.0 - mix_value) + dry_right * gain * mix_value;
            if !self.fast_db.is_finite()
                || !self.slow_db.is_finite()
                || !self.smoothed_gain_db.is_finite()
                || !left[index].is_finite()
                || !right[index].is_finite()
            {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.fast_db = DETECTOR_FLOOR_DB;
        self.slow_db = DETECTOR_FLOOR_DB;
        self.smoothed_gain_db = 0.0;
    }
}

fn envelope_db(current: f32, input: f32, attack_coeff: f32, release_coeff: f32) -> f32 {
    let coefficient = if input > current {
        attack_coeff
    } else {
        release_coeff
    };
    input + coefficient * (current - input)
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
    use super::super::test_support::{assert_block_size_and_reset_determinism, span};
    use super::TransientShaperRuntime;
    use crate::compiler::{CompiledTransientShaperParameters, CompiledTransientShaperProcessor};
    use crate::parameter::ParameterHandle;

    const SAMPLE_RATE: f64 = 48_000.0;

    fn compiled() -> CompiledTransientShaperProcessor {
        CompiledTransientShaperProcessor {
            fast_attack_coeff: 0.0,
            fast_release_coeff: 0.99,
            slow_attack_coeff: 0.99,
            slow_release_coeff: 0.999,
            gain_smooth_coeff: 0.9,
            parameters: CompiledTransientShaperParameters {
                attack: ParameterHandle::new(0),
                sustain: ParameterHandle::new(1),
                mix: ParameterHandle::new(2),
            },
        }
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn sine(frequency_hz: f64, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / SAMPLE_RATE;
                amplitude * (0.5 + 0.5 * phase.sin()) as f32
            })
            .collect()
    }

    fn process(
        runtime: &mut TransientShaperRuntime,
        attack: f32,
        sustain: f32,
        mix: f32,
        left: &mut [f32],
        right: &mut [f32],
    ) {
        runtime
            .process(span(attack), span(sustain), span(mix), left, right)
            .expect("transient shaper processes");
    }

    fn step_gain_db(amplitude: f32, index: usize) -> f32 {
        let mut runtime = TransientShaperRuntime::new(&compiled());
        let input = vec![amplitude; 480];
        let mut left = input.clone();
        let mut right = input;
        process(&mut runtime, 1.0, 0.0, 1.0, &mut left, &mut right);
        20.0 * (left[index] / amplitude).log10()
    }

    #[test]
    fn attack_gain_is_independent_of_the_input_level() {
        let loud = step_gain_db(0.5, 6);
        let quiet = step_gain_db(0.063_1, 6);
        assert!((loud - quiet).abs() < 1.0e-3, "loud {loud} quiet {quiet}");
        assert!(loud > 1.0);

        let loud = step_gain_db(0.5, 20);
        let quiet = step_gain_db(0.063_1, 20);
        assert!((loud - quiet).abs() < 1.0e-3, "loud {loud} quiet {quiet}");
    }

    #[test]
    fn the_floor_taper_bypasses_very_quiet_signals() {
        let mut runtime = TransientShaperRuntime::new(&compiled());
        let input = vec![0.000_18_f32; 480];
        let mut left = input.clone();
        let mut right = input.clone();
        process(&mut runtime, 1.0, 1.0, 1.0, &mut left, &mut right);

        assert!(
            left.iter()
                .zip(&input)
                .all(|(output, input)| (*output - *input).abs() < 1.0e-8)
        );
    }

    #[test]
    fn the_output_gain_is_smoothed_towards_its_target() {
        let mut runtime = TransientShaperRuntime::new(&compiled());
        let mut previous = runtime.smoothed_gain_db;
        let mut peak = 0.0_f32;
        for index in 0..200 {
            let input = if index < 32 { 0.0_f32 } else { 0.5 };
            let mut left = [input];
            let mut right = [input];
            process(&mut runtime, 1.0, 0.0, 1.0, &mut left, &mut right);
            let step = (runtime.smoothed_gain_db - previous).abs();
            assert!(step <= 1.2 + 1.0e-4, "step {step} at {index}");
            previous = runtime.smoothed_gain_db;
            peak = peak.max(runtime.smoothed_gain_db);
        }

        assert!((peak - 12.0).abs() < 0.01, "peak {peak}");
        assert!(runtime.smoothed_gain_db > 11.9);
    }

    #[test]
    fn block_sizes_and_reset_reproduce_the_same_output() {
        let input: Vec<f32> = sine(220.0, 1_024, 0.4);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 17, 32, 256],
            0.0,
            |_| TransientShaperRuntime::new(&compiled()),
            |runtime, block, _, _| {
                let mut right = block.to_vec();
                process(runtime, 1.0, -1.0, 1.0, block, &mut right);
            },
            TransientShaperRuntime::reset,
        );
    }

    #[test]
    fn process_does_not_allocate() {
        let mut runtime = TransientShaperRuntime::new(&compiled());
        let mut left = [0.5_f32; 256];
        let mut right = left;
        let allocations = crate::test_allocator::count_allocations(|| {
            process(&mut runtime, 1.0, -1.0, 1.0, &mut left, &mut right);
        });
        assert_eq!(allocations, 0);
    }
}
