use crate::compiler::{CompiledEnvelopeDetectionMode, CompiledEnvelopeTransferProcessor};
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::external_audio::{ExternalAudioBlock, ExternalInputDelay};

use super::ValueSpan;

pub(crate) struct EnvelopeTransferRuntime {
    attack_coeff: f32,
    release_coeff: f32,
    detection_mode: CompiledEnvelopeDetectionMode,
    rms_coeff: f32,
    curve: f32,
    envelope: f32,
    rms_state: f32,
    external_input: ExternalInputDelay,
}

impl EnvelopeTransferRuntime {
    pub(crate) fn new(compiled: &CompiledEnvelopeTransferProcessor) -> Self {
        Self {
            attack_coeff: compiled.attack_coeff,
            release_coeff: compiled.release_coeff,
            detection_mode: compiled.detection_mode,
            rms_coeff: compiled.rms_coeff,
            curve: compiled.curve,
            envelope: 0.0,
            rms_state: 0.0,
            external_input: ExternalInputDelay::new(compiled.external_input_alignment_frames),
        }
    }

    pub(crate) fn process(
        &mut self,
        input_gain_db: ValueSpan,
        floor_db: ValueSpan,
        mix: ValueSpan,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let frames = left.len();
        for index in 0..frames {
            let input_gain = 10.0_f32.powf(input_gain_db.value_at(index, frames) / 20.0);
            let floor = floor_db.value_at(index, frames);
            let mix_value = mix.value_at(index, frames);
            let (external_left, external_right) = self.external_input.next(external, index);
            let raw = match self.detection_mode {
                CompiledEnvelopeDetectionMode::Peak => {
                    external_left.abs().max(external_right.abs())
                }
                CompiledEnvelopeDetectionMode::Rms => {
                    let power = f32::midpoint(
                        external_left * external_left,
                        external_right * external_right,
                    );
                    self.rms_state =
                        self.rms_coeff * self.rms_state + (1.0 - self.rms_coeff) * power;
                    self.rms_state.sqrt()
                }
            };
            let target = (raw * input_gain).tanh();
            let coefficient = if target > self.envelope {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.envelope = (target + coefficient * (self.envelope - target)).clamp(0.0, 1.0);
            let floor_clamped = floor.clamp(-96.0, 0.0);
            let gain = if floor_clamped.abs() <= f32::EPSILON {
                1.0
            } else {
                let shaped = self.envelope.powf(self.curve);
                10.0_f32.powf(floor_clamped * (1.0 - shaped) / 20.0)
            };
            let wet_left = left[index] * gain;
            let wet_right = right[index] * gain;
            left[index] = left[index] * (1.0 - mix_value) + wet_left * mix_value;
            right[index] = right[index] * (1.0 - mix_value) + wet_right * mix_value;
            if !input_gain.is_finite()
                || !floor.is_finite()
                || !mix_value.is_finite()
                || !self.envelope.is_finite()
                || !left[index].is_finite()
                || !right[index].is_finite()
            {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.envelope = 0.0;
        self.rms_state = 0.0;
        self.external_input.reset();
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
    use super::EnvelopeTransferRuntime;
    use crate::compiler::{
        CompiledEnvelopeDetectionMode, CompiledEnvelopeTransferParameters,
        CompiledEnvelopeTransferProcessor,
    };
    use crate::parameter::ParameterHandle;
    use crate::runtime::external_audio::ExternalAudioBlock;

    fn compiled() -> CompiledEnvelopeTransferProcessor {
        CompiledEnvelopeTransferProcessor {
            attack_coeff: 0.5,
            release_coeff: 0.99,
            detection_mode: CompiledEnvelopeDetectionMode::Peak,
            rms_coeff: 0.999,
            curve: 1.0,
            parameters: CompiledEnvelopeTransferParameters {
                input_gain_db: ParameterHandle::new(0),
                floor_db: ParameterHandle::new(1),
                mix: ParameterHandle::new(2),
            },
            external_input_alignment_frames: 0,
        }
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn sine(frequency_hz: f64, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
                amplitude * phase.sin() as f32
            })
            .collect()
    }

    fn process(
        runtime: &mut EnvelopeTransferRuntime,
        external_left: &[f32],
        external_right: &[f32],
        input_gain_db: f32,
        left: &mut [f32],
        right: &mut [f32],
    ) {
        let channels: [&[f32]; 2] = [external_left, external_right];
        runtime
            .process(
                span(input_gain_db),
                span(-96.0),
                span(1.0),
                ExternalAudioBlock::new(&channels),
                left,
                right,
            )
            .expect("envelope transfer processes");
    }

    fn gains(
        runtime: &mut EnvelopeTransferRuntime,
        external_left: &[f32],
        external_right: &[f32],
    ) -> Vec<f32> {
        let frames = external_left.len();
        let mut left = vec![1.0_f32; frames];
        let mut right = left.clone();
        process(
            runtime,
            external_left,
            external_right,
            0.0,
            &mut left,
            &mut right,
        );
        left
    }

    fn pulse_train(frames: usize, period: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| if index % period == 0 { 1.0 } else { 0.0 })
            .collect()
    }

    #[test]
    fn rms_detection_smooths_the_envelope_of_a_pulse_train() {
        let pulses = pulse_train(4_800, 240);
        let ripple = |mode| {
            let mut runtime = EnvelopeTransferRuntime::new(&CompiledEnvelopeTransferProcessor {
                detection_mode: mode,
                ..compiled()
            });
            let gains = gains(&mut runtime, &pulses, &pulses);
            let settled = &gains[2_400..];
            let maximum = settled.iter().copied().fold(0.0_f32, f32::max);
            let minimum = settled.iter().copied().fold(f32::MAX, f32::min);
            maximum - minimum
        };

        assert!(
            ripple(CompiledEnvelopeDetectionMode::Rms)
                < ripple(CompiledEnvelopeDetectionMode::Peak)
        );
    }

    #[test]
    fn saturation_keeps_an_overdriven_input_below_unity_gain() {
        let settled_gain = |amplitude: f32| {
            let input = [amplitude; 512];
            let mut runtime = EnvelopeTransferRuntime::new(&compiled());
            let mut left = [1.0_f32; 512];
            let mut right = left;
            process(&mut runtime, &input, &input, 24.0, &mut left, &mut right);
            assert!(left.iter().all(|gain| gain.is_finite()));
            left[256]
        };

        let overdriven = settled_gain(0.3);
        let saturated = settled_gain(0.9);
        assert!(
            overdriven < 1.0 && overdriven > 0.5,
            "overdriven {overdriven}"
        );
        assert!(
            saturated >= overdriven && saturated <= 1.0,
            "saturated {saturated}"
        );
    }

    #[test]
    fn the_curve_changes_the_mid_level_response() {
        let input = [0.25_f32; 1_024];
        let response = |curve: f32| {
            let mut runtime = EnvelopeTransferRuntime::new(&CompiledEnvelopeTransferProcessor {
                curve,
                ..compiled()
            });
            gains(&mut runtime, &input, &input)[800]
        };

        let wide = response(0.5);
        let narrow = response(2.0);
        assert!(narrow < wide * 0.5, "wide {wide} narrow {narrow}");
    }

    #[test]
    fn block_sizes_and_reset_reproduce_the_same_output() {
        let frames = 1_024;
        let mut external = vec![0.0_f32; frames];
        external[100] = 1.0;
        let input: Vec<f32> = sine(220.0, frames, 0.5);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 17, 32, 256],
            0.0,
            |_| EnvelopeTransferRuntime::new(&compiled()),
            |runtime, block, offset, _| {
                let external = &external[offset..offset + block.len()];
                let mut right = block.to_vec();
                process(runtime, external, external, 0.0, block, &mut right);
            },
            EnvelopeTransferRuntime::reset,
        );
    }

    #[test]
    fn process_does_not_allocate() {
        let mut runtime = EnvelopeTransferRuntime::new(&compiled());
        let external = [0.5_f32; 256];
        let mut left = [0.5_f32; 256];
        let mut right = left;
        let allocations = crate::test_allocator::count_allocations(|| {
            process(
                &mut runtime,
                &external,
                &external,
                0.0,
                &mut left,
                &mut right,
            );
        });
        assert_eq!(allocations, 0);
    }
}
