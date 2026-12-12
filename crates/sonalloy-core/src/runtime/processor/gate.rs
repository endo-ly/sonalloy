use crate::compiler::{CompiledDynamicsDetector, CompiledGateProcessor};
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::external_audio::{ExternalAudioBlock, ExternalInputDelay};

use super::ValueSpan;

const DETECTOR_FLOOR_LINEAR: f32 = 1.0e-12;

pub(crate) struct GateRuntime {
    detector: f32,
    gate_state: f32,
    open: bool,
    hold_remaining: usize,
    detector_attack_coeff: f32,
    detector_release_coeff: f32,
    attack_coeff: f32,
    release_coeff: f32,
    hold_frames: usize,
    hysteresis_db: f32,
    delay_left: Vec<f32>,
    delay_right: Vec<f32>,
    delay_pos: usize,
    external_input: Option<ExternalInputDelay>,
}

impl GateRuntime {
    pub(crate) fn new(compiled: &CompiledGateProcessor) -> Self {
        Self {
            detector: 0.0,
            gate_state: 0.0,
            open: false,
            hold_remaining: 0,
            detector_attack_coeff: compiled.detector_attack_coeff,
            detector_release_coeff: compiled.detector_release_coeff,
            attack_coeff: compiled.attack_coeff,
            release_coeff: compiled.release_coeff,
            hold_frames: compiled.hold_frames,
            hysteresis_db: compiled.hysteresis_db,
            delay_left: vec![0.0; compiled.latency_frames],
            delay_right: vec![0.0; compiled.latency_frames],
            delay_pos: 0,
            external_input: (compiled.detector == CompiledDynamicsDetector::ExternalAudio)
                .then(|| ExternalInputDelay::new(compiled.external_input_alignment_frames)),
        }
    }

    pub(crate) fn process(
        &mut self,
        threshold_db: ValueSpan,
        range_db: ValueSpan,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let frames = left.len();
        for index in 0..frames {
            let threshold = threshold_db.value_at(index, frames);
            let range = range_db.value_at(index, frames);
            let input_left = left[index];
            let input_right = right[index];
            let (carrier_left, carrier_right) = self.delay_carrier(input_left, input_right);
            let (detector_left, detector_right) =
                if let Some(external_input) = self.external_input.as_mut() {
                    external_input.next(external, index)
                } else {
                    (input_left, input_right)
                };
            let input_level = detector_left.abs().max(detector_right.abs());
            if !threshold.is_finite()
                || !range.is_finite()
                || !input_level.is_finite()
                || !self.hysteresis_db.is_finite()
            {
                return Err(non_finite());
            }
            let detector_coeff = if input_level > self.detector {
                self.detector_attack_coeff
            } else {
                self.detector_release_coeff
            };
            self.detector = input_level + detector_coeff * (self.detector - input_level);
            let detector_db = 20.0 * self.detector.max(DETECTOR_FLOOR_LINEAR).log10();
            if !self.open && detector_db >= threshold {
                self.open = true;
                self.hold_remaining = self.hold_frames;
            } else if self.open && detector_db < threshold - self.hysteresis_db {
                if self.hold_remaining == 0 {
                    self.open = false;
                } else {
                    self.hold_remaining -= 1;
                }
            } else if self.open {
                self.hold_remaining = self.hold_frames;
            }
            let target_state = if self.open { 1.0 } else { 0.0 };
            let coefficient = if target_state > self.gate_state {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.gate_state =
                (target_state + coefficient * (self.gate_state - target_state)).clamp(0.0, 1.0);
            if range.abs() <= f32::EPSILON {
                left[index] = carrier_left;
                right[index] = carrier_right;
            } else {
                let shaped = self.gate_state * self.gate_state * (3.0 - 2.0 * self.gate_state);
                let gain_db = range.clamp(-96.0, 0.0) * (1.0 - shaped);
                let gain = 10.0_f32.powf(gain_db / 20.0);
                left[index] = carrier_left * gain;
                right[index] = carrier_right * gain;
            }
            if !self.gate_state.is_finite() || !left[index].is_finite() || !right[index].is_finite()
            {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.detector = 0.0;
        self.gate_state = 0.0;
        self.open = false;
        self.hold_remaining = 0;
        self.delay_left.fill(0.0);
        self.delay_right.fill(0.0);
        self.delay_pos = 0;
        if let Some(external_input) = self.external_input.as_mut() {
            external_input.reset();
        }
    }

    fn delay_carrier(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.delay_left.is_empty() {
            return (left, right);
        }
        let carrier_left = self.delay_left[self.delay_pos];
        let carrier_right = self.delay_right[self.delay_pos];
        self.delay_left[self.delay_pos] = left;
        self.delay_right[self.delay_pos] = right;
        self.delay_pos = (self.delay_pos + 1) % self.delay_left.len();
        (carrier_left, carrier_right)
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
    use super::super::test_support::{assert_block_size_and_reset_determinism, span};
    use super::GateRuntime;
    use crate::compiler::{
        CompiledDynamicsDetector, CompiledGateParameters, CompiledGateProcessor,
    };
    use crate::parameter::ParameterHandle;
    use crate::runtime::external_audio::ExternalAudioBlock;

    fn compiled(latency_frames: usize) -> CompiledGateProcessor {
        CompiledGateProcessor {
            hysteresis_db: 3.0,
            detector_attack_coeff: 0.0,
            detector_release_coeff: 0.9,
            attack_coeff: 0.0,
            hold_frames: 2,
            release_coeff: 0.5,
            detector: CompiledDynamicsDetector::SelfSignal,
            latency_frames,
            external_input_alignment_frames: 0,
            parameters: CompiledGateParameters {
                threshold_db: ParameterHandle::new(0),
                range_db: ParameterHandle::new(1),
            },
        }
    }

    fn process(runtime: &mut GateRuntime, left: &mut [f32], right: &mut [f32]) {
        runtime
            .process(
                span(-20.0),
                span(-96.0),
                ExternalAudioBlock::new(&[]),
                left,
                right,
            )
            .expect("gate processes");
    }

    #[test]
    fn lookahead_keeps_the_attack_head_of_a_step() {
        let burst: Vec<f32> = (0..512)
            .map(|index| {
                if (128..300).contains(&index) {
                    0.5_f32
                } else {
                    0.0
                }
            })
            .collect();
        let render = |latency_frames: usize| {
            let mut runtime = GateRuntime::new(&CompiledGateProcessor {
                attack_coeff: 0.9,
                ..compiled(latency_frames)
            });
            let mut left = burst.clone();
            let mut right = burst.clone();
            process(&mut runtime, &mut left, &mut right);
            left
        };

        let keyed = render(96);
        assert!(
            keyed[128..224].iter().all(|sample| sample.abs() < 1.0e-4),
            "lookahead gate emitted the carrier before its delay"
        );
        assert!((keyed[224] - 0.5).abs() < 1.0e-4, "head {}", keyed[224]);

        let direct = render(0);
        assert!(
            direct[128].abs() < 0.5 * 0.01,
            "direct gate did not attenuate the head"
        );
        assert!(direct[200].abs() > 0.1, "direct gate never opened");
    }

    fn gain_rate_profile(samples: &[(f32, f32)]) -> Vec<(f32, f32)> {
        samples
            .windows(2)
            .filter_map(|pair| {
                let state_step = pair[1].0 - pair[0].0;
                (state_step.abs() > 1.0e-4).then(|| {
                    (
                        f32::midpoint(pair[0].0, pair[1].0),
                        (pair[1].1 - pair[0].1) / state_step,
                    )
                })
            })
            .collect()
    }

    fn rate_near(profile: &[(f32, f32)], state: f32) -> f32 {
        profile
            .iter()
            .min_by(|left, right| (left.0 - state).abs().total_cmp(&(right.0 - state).abs()))
            .expect("rate profile is not empty")
            .1
            .abs()
    }

    #[test]
    fn transitions_follow_an_s_curve_in_the_db_domain() {
        let mut runtime = GateRuntime::new(&CompiledGateProcessor {
            attack_coeff: 0.999,
            release_coeff: 0.999,
            ..compiled(0)
        });
        let mut opening = Vec::new();
        let mut closing = Vec::new();
        let mut maximum_step = 0.0_f32;
        let mut last_db = 0.0_f32;
        for index in 0..8_000 {
            let input = if index < 4_000 { 0.5_f32 } else { 0.001 };
            let mut left = [input];
            let mut right = [input];
            process(&mut runtime, &mut left, &mut right);
            let gain_db = 20.0 * (left[0] / input).log10();
            if index < 4_000 {
                opening.push((runtime.gate_state, gain_db));
            } else {
                closing.push((runtime.gate_state, gain_db));
            }
            if index > 0 {
                maximum_step = maximum_step.max((gain_db - last_db).abs());
            }
            last_db = gain_db;
        }

        let opening = gain_rate_profile(&opening);
        let mut closing_reversed = closing;
        closing_reversed.reverse();
        let closing = gain_rate_profile(&closing_reversed);
        for (name, profile) in [("opening", opening), ("closing", closing)] {
            let quarter = rate_near(&profile, 0.25);
            let middle = rate_near(&profile, 0.5);
            let three_quarters = rate_near(&profile, 0.75);
            assert!(middle > quarter * 1.25, "{name} {quarter} {middle}");
            assert!(
                middle > three_quarters * 1.25,
                "{name} {middle} {three_quarters}"
            );
            assert!(
                (quarter - three_quarters).abs() < middle * 0.05,
                "{name} {quarter} {three_quarters}"
            );
        }
        assert!(maximum_step < 1.0, "step {maximum_step}");
    }

    #[test]
    fn zero_range_keeps_a_closed_gate_at_unity() {
        let mut runtime = GateRuntime::new(&compiled(0));
        let original_left = [0.001, -0.002, 0.003, -0.004];
        let original_right = [-0.004, 0.003, -0.002, 0.001];
        let mut left = original_left;
        let mut right = original_right;
        runtime
            .process(
                span(-20.0),
                span(0.0),
                ExternalAudioBlock::new(&[]),
                &mut left,
                &mut right,
            )
            .expect("unity-range gate processes");

        assert!(
            left.iter()
                .zip(original_left)
                .all(|(actual, expected)| actual.to_bits() == expected.to_bits())
        );
        assert!(
            right
                .iter()
                .zip(original_right)
                .all(|(actual, expected)| actual.to_bits() == expected.to_bits())
        );
    }

    #[test]
    fn block_sizes_and_reset_reproduce_the_same_output() {
        let input: Vec<f32> = (0..512)
            .map(|index| {
                if (64..256).contains(&index) {
                    0.5_f32
                } else {
                    0.0
                }
            })
            .collect();
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 17, 32, 256],
            0.0,
            |_| GateRuntime::new(&compiled(96)),
            |runtime, block, _, _| {
                let mut right = block.to_vec();
                process(runtime, block, &mut right);
            },
            GateRuntime::reset,
        );
    }

    #[test]
    fn process_does_not_allocate() {
        let mut runtime = GateRuntime::new(&compiled(96));
        let mut left = [0.5_f32; 256];
        let mut right = left;
        let allocations = crate::test_allocator::count_allocations(|| {
            process(&mut runtime, &mut left, &mut right);
        });
        assert_eq!(allocations, 0);
    }
}
