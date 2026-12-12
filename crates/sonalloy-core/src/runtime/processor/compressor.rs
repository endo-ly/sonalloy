use crate::compiler::{
    CompiledCompressorDetectionMode, CompiledCompressorProcessor, CompiledDynamicsDetector,
    CompiledTptHpf, db_to_linear,
};
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::dsp::{ProgramDependentRelease, RmsDetector, SvfFilter, level_to_db, one_pole};
use crate::runtime::external_audio::{ExternalAudioBlock, ExternalInputDelay};

use super::ValueSpan;

pub(crate) struct CompressorRuntime {
    attack_coeff: f32,
    release_coeff: f32,
    auto_release: bool,
    knee_db: f32,
    detection_mode: CompiledCompressorDetectionMode,
    sidechain_hpf: Option<CompiledTptHpf>,
    hpf_left: SvfFilter,
    hpf_right: SvfFilter,
    stereo_link: f32,
    rms: [RmsDetector; 2],
    reduction_db: [f32; 2],
    release: [ProgramDependentRelease; 2],
    external_input: Option<ExternalInputDelay>,
}

impl CompressorRuntime {
    pub(crate) fn new(compiled: &CompiledCompressorProcessor) -> Self {
        Self {
            attack_coeff: compiled.attack_coeff,
            release_coeff: compiled.release_coeff,
            auto_release: compiled.auto_release,
            knee_db: compiled.knee_db,
            detection_mode: compiled.detection_mode,
            sidechain_hpf: compiled.sidechain_hpf,
            hpf_left: SvfFilter::default(),
            hpf_right: SvfFilter::default(),
            stereo_link: compiled.stereo_link,
            rms: [RmsDetector::new(compiled.rms_coeff); 2],
            reduction_db: [0.0; 2],
            release: [ProgramDependentRelease::new(
                compiled.program_coeff,
                compiled.release_fast_coeff,
                compiled.release_slow_coeff,
            ); 2],
            external_input: (compiled.detector == CompiledDynamicsDetector::ExternalAudio)
                .then(|| ExternalInputDelay::new(compiled.external_input_alignment_frames)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process(
        &mut self,
        threshold_db: ValueSpan,
        ratio: ValueSpan,
        makeup_gain_db: ValueSpan,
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
            let threshold = threshold_db.value_at(index, frames);
            let ratio = ratio.value_at(index, frames);
            let makeup = makeup_gain_db.value_at(index, frames);
            let mix = mix.value_at(index, frames);
            let input_left = left[index];
            let input_right = right[index];
            if !input_left.is_finite()
                || !input_right.is_finite()
                || !threshold.is_finite()
                || !ratio.is_finite()
                || !makeup.is_finite()
                || !mix.is_finite()
            {
                return Err(non_finite());
            }
            let (detector_left, detector_right) =
                if let Some(external_input) = self.external_input.as_mut() {
                    external_input.next(external, index)
                } else {
                    (input_left, input_right)
                };
            let (detector_left, detector_right) =
                self.high_pass_sidechain(detector_left, detector_right);
            let (level_left, level_right) = self.detect(detector_left, detector_right);
            let linked = level_left.max(level_right);
            let lambda = self.stereo_link;
            let effective_left = (1.0 - lambda) * level_left + lambda * linked;
            let effective_right = (1.0 - lambda) * level_right + lambda * linked;
            let targets = [
                compression_reduction(level_to_db(effective_left), threshold, ratio, self.knee_db),
                compression_reduction(level_to_db(effective_right), threshold, ratio, self.knee_db),
            ];
            for (channel, target) in targets.into_iter().enumerate() {
                let release = &mut self.release[channel];
                release.advance(self.reduction_db[channel]);
                let coefficient = if target < self.reduction_db[channel] {
                    self.attack_coeff
                } else if self.auto_release {
                    release.release_coeff()
                } else {
                    self.release_coeff
                };
                self.reduction_db[channel] =
                    one_pole(self.reduction_db[channel], target, coefficient);
            }
            let wet_gain_left = db_to_linear(self.reduction_db[0] + makeup);
            let wet_gain_right = db_to_linear(self.reduction_db[1] + makeup);
            left[index] = input_left * (1.0 - mix) + input_left * wet_gain_left * mix;
            right[index] = input_right * (1.0 - mix) + input_right * wet_gain_right * mix;
            if !self.reduction_db[0].is_finite()
                || !self.reduction_db[1].is_finite()
                || !left[index].is_finite()
                || !right[index].is_finite()
            {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        for detector in &mut self.rms {
            detector.reset();
        }
        for release in &mut self.release {
            release.reset();
        }
        self.reduction_db = [0.0; 2];
        self.hpf_left.reset();
        self.hpf_right.reset();
        if let Some(external_input) = self.external_input.as_mut() {
            external_input.reset();
        }
    }

    fn high_pass_sidechain(&mut self, left: f32, right: f32) -> (f32, f32) {
        if let Some(sidechain_hpf) = self.sidechain_hpf {
            let coefficients = sidechain_hpf.coefficients();
            (
                self.hpf_left.process_with_coeffs(left, coefficients),
                self.hpf_right.process_with_coeffs(right, coefficients),
            )
        } else {
            (left, right)
        }
    }

    fn detect(&mut self, left: f32, right: f32) -> (f32, f32) {
        match self.detection_mode {
            CompiledCompressorDetectionMode::Peak => (left.abs(), right.abs()),
            CompiledCompressorDetectionMode::Rms => (
                self.rms[0].process(left * left),
                self.rms[1].process(right * right),
            ),
            CompiledCompressorDetectionMode::PeakRms => (
                f32::midpoint(left.abs(), self.rms[0].process(left * left)),
                f32::midpoint(right.abs(), self.rms[1].process(right * right)),
            ),
        }
    }
}

fn compression_reduction(level_db: f32, threshold_db: f32, ratio: f32, knee_db: f32) -> f32 {
    let slope = 1.0 - 1.0 / ratio.max(1.0);
    let over = level_db - threshold_db;
    if knee_db <= 0.0 || over > knee_db * 0.5 {
        -slope * over.max(0.0)
    } else if over < -knee_db * 0.5 {
        0.0
    } else {
        -slope * (over + knee_db * 0.5).powi(2) / (2.0 * knee_db)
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
    use super::super::test_support::{assert_block_size_and_reset_determinism, sine, span};
    use super::CompressorRuntime;
    use crate::compiler::{
        CompiledCompressorDetectionMode, CompiledCompressorParameters, CompiledCompressorProcessor,
        CompiledDynamicsDetector, CompiledTptHpf,
    };
    use crate::parameter::ParameterHandle;
    use crate::runtime::external_audio::ExternalAudioBlock;

    const SAMPLE_RATE: f64 = 48_000.0;

    fn compiled() -> CompiledCompressorProcessor {
        CompiledCompressorProcessor {
            attack_coeff: 0.0,
            release_coeff: 0.9,
            release_fast_coeff: 0.9,
            release_slow_coeff: 0.999_9,
            program_coeff: 0.999,
            auto_release: false,
            knee_db: 0.0,
            detection_mode: CompiledCompressorDetectionMode::Peak,
            rms_coeff: 0.999_5,
            sidechain_hpf: None,
            stereo_link: 1.0,
            detector: CompiledDynamicsDetector::SelfSignal,
            external_input_alignment_frames: 0,
            parameters: CompiledCompressorParameters {
                threshold_db: ParameterHandle::new(0),
                ratio: ParameterHandle::new(1),
                makeup_gain_db: ParameterHandle::new(2),
                mix: ParameterHandle::new(3),
            },
        }
    }

    fn process(runtime: &mut CompressorRuntime, left: &mut [f32], right: &mut [f32]) {
        runtime
            .process(
                span(-12.0),
                span(8.0),
                span(0.0),
                span(1.0),
                ExternalAudioBlock::new(&[]),
                left,
                right,
            )
            .expect("compressor processes");
    }

    fn deepest_reduction(runtime: &mut CompressorRuntime, input: &[f32]) -> f32 {
        let mut deepest = 0.0_f32;
        for sample in input {
            let mut left = [*sample];
            let mut right = [*sample];
            process(runtime, &mut left, &mut right);
            deepest = deepest
                .min(runtime.reduction_db[0])
                .min(runtime.reduction_db[1]);
        }
        deepest
    }

    #[test]
    fn detection_modes_reduce_a_high_crest_signal_by_decreasing_depth() {
        let mut signal = vec![0.05_f32; 4_800];
        signal[0] = 0.9;
        let depths = [
            CompiledCompressorDetectionMode::Peak,
            CompiledCompressorDetectionMode::PeakRms,
            CompiledCompressorDetectionMode::Rms,
        ]
        .map(|mode| {
            let mut runtime = CompressorRuntime::new(&CompiledCompressorProcessor {
                detection_mode: mode,
                ..compiled()
            });
            deepest_reduction(&mut runtime, &signal)
        });

        assert!(depths[0] < depths[1], "peak {depths:?}");
        assert!(depths[1] < depths[2], "peak/rms {depths:?}");
    }

    #[test]
    fn sidechain_high_pass_removes_low_frequency_gain_reduction() {
        let low_tone = sine(40.0, 4_800, SAMPLE_RATE, 1.0, 0.0);
        let mut filtered = CompressorRuntime::new(&CompiledCompressorProcessor {
            sidechain_hpf: Some(CompiledTptHpf::butterworth(120.0, SAMPLE_RATE)),
            ..compiled()
        });
        let mut filtered_left = low_tone.clone();
        let mut filtered_right = low_tone.clone();
        process(&mut filtered, &mut filtered_left, &mut filtered_right);
        let mut plain = CompressorRuntime::new(&compiled());
        let mut plain_left = low_tone.clone();
        let mut plain_right = low_tone;
        process(&mut plain, &mut plain_left, &mut plain_right);

        let filtered_gain = filtered_left[4_000].abs();
        let plain_gain = plain_left[4_000].abs();
        assert!(
            filtered_gain > plain_gain * 2.0,
            "filtered {filtered_gain} plain {plain_gain}"
        );
    }

    #[test]
    fn stereo_link_blends_towards_the_louder_channel() {
        let input_left = [0.8_f32; 256];
        let input_right = [0.2_f32; 256];
        let gains = [0.0_f32, 0.5, 1.0].map(|stereo_link| {
            let mut runtime = CompressorRuntime::new(&CompiledCompressorProcessor {
                stereo_link,
                ..compiled()
            });
            let mut left = input_left;
            let mut right = input_right;
            process(&mut runtime, &mut left, &mut right);
            (left[255] / input_left[255], right[255] / input_right[255])
        });

        assert!(
            gains[0].1 > gains[1].1 && gains[1].1 > gains[2].1,
            "{gains:?}"
        );
        assert!(gains[2].0 < 1.0, "{gains:?}");
        assert!((gains[2].0 - gains[2].1).abs() < 1.0e-6, "{gains:?}");
    }

    #[test]
    fn auto_release_recovers_slower_after_a_sustained_program() {
        fn recovery_frames(sustained_frames: usize) -> usize {
            let mut runtime = CompressorRuntime::new(&CompiledCompressorProcessor {
                auto_release: true,
                ..compiled()
            });
            let mut reduced = false;
            let mut recovered = None;
            for index in 0..20_000 {
                let input = if index < sustained_frames {
                    0.8_f32
                } else {
                    0.0
                };
                let mut left = [input];
                let mut right = [input];
                process(&mut runtime, &mut left, &mut right);
                if !reduced && runtime.reduction_db[0] < -6.0 {
                    reduced = true;
                } else if reduced && recovered.is_none() && runtime.reduction_db[0] > -5.0 {
                    recovered = Some(index);
                }
            }
            recovered.expect("release completes")
        }

        assert!(recovery_frames(1) < recovery_frames(4_800));
    }

    #[test]
    fn block_sizes_and_reset_reproduce_the_same_output() {
        let input = sine(220.0, 1_024, SAMPLE_RATE, 1.0, 0.0);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 17, 32, 256],
            0.0,
            |_| CompressorRuntime::new(&compiled()),
            |runtime, block, _, _| {
                let mut right = block.to_vec();
                process(runtime, block, &mut right);
            },
            CompressorRuntime::reset,
        );
    }

    #[test]
    fn process_does_not_allocate() {
        let mut runtime = CompressorRuntime::new(&compiled());
        let mut left = [0.5_f32; 256];
        let mut right = left;
        let allocations = crate::test_allocator::count_allocations(|| {
            process(&mut runtime, &mut left, &mut right);
        });
        assert_eq!(allocations, 0);
    }
}
