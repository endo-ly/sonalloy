use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sonalloy_runtime::audio::PreparedConvolutionAsset;
use sonalloy_runtime::dsp::{TRUE_PEAK_GROUP_DELAY_FRAMES, db_to_linear, one_pole_coeff};
use sonalloy_runtime::ir::convolution::{
    CONVOLUTION_LATENCY_FRAMES, PreparedConvolutionIr, prepare_convolution_ir,
};
use sonalloy_runtime::ir::{
    CompiledBitcrusherParameters, CompiledBitcrusherProcessor, CompiledChorusProcessor,
    CompiledCompressorDetectionMode, CompiledCompressorParameters, CompiledCompressorProcessor,
    CompiledConvolutionParameters, CompiledConvolutionProcessor, CompiledDelayProcessor,
    CompiledDelayTap, CompiledDelayTime, CompiledDriveProcessor, CompiledDynamicsDetector,
    CompiledEnvelopeDetectionMode, CompiledEnvelopeTransferParameters,
    CompiledEnvelopeTransferProcessor, CompiledEqParameters, CompiledEqProcessor,
    CompiledFilterParameters, CompiledFilterProcessor, CompiledFlangerProcessor,
    CompiledFormantBand, CompiledFormantProcessor, CompiledFormantProcessorParameters,
    CompiledFormantProfile, CompiledFrequencyShifterParameters, CompiledFrequencyShifterProcessor,
    CompiledGateParameters, CompiledGateProcessor, CompiledLadderFilterParameters,
    CompiledLadderFilterProcessor, CompiledLimiterParameters, CompiledLimiterProcessor,
    CompiledModulationDelayParameters, CompiledPhaserParameters, CompiledPhaserProcessor,
    CompiledProcessor, CompiledProcessorKind, CompiledResonatorParameters,
    CompiledResonatorProcessor, CompiledReverbProcessor, CompiledReverbTopology,
    CompiledSpectralMorphParameters, CompiledSpectralMorphProcessor, CompiledTptHpf,
    CompiledTransientShaperParameters, CompiledTransientShaperProcessor, CompiledVocoderParameters,
    CompiledVocoderProcessor, ReverbEarlyTap, ReverbOutputTap, ReverbTapSource,
};
use sonalloy_schema::definition::{
    BitcrusherProcessorDefinition, ChorusProcessorDefinition, CompressorDetectionMode,
    CompressorProcessorDefinition, ConvolutionProcessorDefinition, DelayProcessorDefinition,
    DelayTimeDefinition, DelayTimeUnit, DriveProcessorDefinition, DynamicsDetectorDefinition,
    EnvelopeDetectionMode, EnvelopeTransferProcessorDefinition, EqProcessorDefinition,
    FilterProcessorDefinition, FlangerProcessorDefinition, FormantProcessorDefinition,
    FrequencyShifterProcessorDefinition, GateProcessorDefinition, LadderFilterProcessorDefinition,
    LimiterProcessorDefinition, PhaserProcessorDefinition, ProcessorDefinition,
    ResonatorProcessorDefinition, ReverbProcessorDefinition, ReverbTopology,
    SpectralMorphProcessorDefinition, TransientShaperProcessorDefinition,
    VocoderProcessorDefinition,
};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};
use sonalloy_schema::parameter::{
    ParameterCatalog, ParameterHandle, global_processor_parameter_id, layer_processor_parameter_id,
    voice_processor_parameter_id,
};

use crate::asset::AssetError;

use super::{
    AssetCacheKey, asset_diagnostic, effective_max_cutoff, prepare_cached_convolution_asset,
};

const MAX_DELAY_RUNTIME_SECONDS: f32 = 16.0;
const FREQUENCY_SHIFTER_LATENCY_FRAMES: usize = 0;

#[derive(Clone, Copy)]
pub(super) enum ProcessorPlacement {
    Layer,
    Voice,
    Global,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_processor_chain(
    processors: &[ProcessorDefinition],
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    base_path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    definition_base_dir: &Path,
    ir_cache: &mut HashMap<AssetCacheKey, Result<PreparedConvolutionAsset, AssetError>>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Box<[CompiledProcessor]> {
    processors
        .iter()
        .enumerate()
        .map(|(index, processor)| {
            compile_processor(
                processor,
                placement,
                layer_id,
                &format!("{base_path}[{index}]"),
                catalog,
                sample_rate,
                definition_base_dir,
                ir_cache,
                diagnostics,
            )
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn compile_processor(
    processor: &ProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    definition_base_dir: &Path,
    ir_cache: &mut HashMap<AssetCacheKey, Result<PreparedConvolutionAsset, AssetError>>,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessor {
    let id = processor.id().to_owned();
    let processor = match processor {
        ProcessorDefinition::Filter(value) => compile_filter_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::LadderFilter(value) => compile_ladder_filter_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Drive(value) => {
            compile_drive_processor(value, placement, layer_id, catalog)
        }
        ProcessorDefinition::Eq(value) => compile_eq_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Formant(value) => {
            compile_formant_processor(value, placement, layer_id, catalog)
        }
        ProcessorDefinition::Resonator(value) => compile_resonator_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Bitcrusher(value) => {
            compile_bitcrusher_processor(value, placement, layer_id, catalog)
        }
        ProcessorDefinition::Chorus(value) => compile_chorus_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Flanger(value) => compile_flanger_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Phaser(value) => compile_phaser_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::FrequencyShifter(value) => compile_frequency_shifter_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Delay(value) => compile_delay_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Reverb(value) => compile_reverb_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Convolution(value) => compile_convolution_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            definition_base_dir,
            ir_cache,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Gate(value) => {
            compile_gate_processor(value, placement, layer_id, catalog, sample_rate)
        }
        ProcessorDefinition::Vocoder(value) => {
            compile_vocoder_processor(value, placement, layer_id, catalog, sample_rate)
        }
        ProcessorDefinition::EnvelopeTransfer(value) => {
            compile_envelope_transfer_processor(value, placement, layer_id, catalog, sample_rate)
        }
        ProcessorDefinition::SpectralMorph(value) => {
            compile_spectral_morph_processor(value, placement, layer_id, catalog)
        }
        ProcessorDefinition::TransientShaper(value) => {
            compile_transient_shaper_processor(value, placement, layer_id, catalog, sample_rate)
        }
        ProcessorDefinition::Compressor(value) => compile_compressor_processor(
            value,
            placement,
            layer_id,
            path,
            catalog,
            sample_rate,
            diagnostics,
        ),
        ProcessorDefinition::Limiter(value) => {
            compile_limiter_processor(value, placement, layer_id, catalog, sample_rate)
        }
    };
    CompiledProcessor { id, processor }
}

fn processor_parameter_handle(
    catalog: &ParameterCatalog,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    processor_id: &str,
    parameter: &str,
) -> ParameterHandle {
    let id = match placement {
        ProcessorPlacement::Layer => layer_processor_parameter_id(
            layer_id.expect("layer processor has a layer id"),
            processor_id,
            parameter,
        ),
        ProcessorPlacement::Voice => voice_processor_parameter_id(processor_id, parameter),
        ProcessorPlacement::Global => global_processor_parameter_id(processor_id, parameter),
    };
    catalog
        .parameter_handle(&id)
        .expect("processor parameter catalog entry exists")
}

fn compile_filter_processor(
    value: &FilterProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    let cutoff = processor_parameter_handle(catalog, placement, layer_id, &value.id, "cutoff");
    let resonance =
        processor_parameter_handle(catalog, placement, layer_id, &value.id, "resonance");
    let effective_max_cutoff_hz = effective_max_cutoff(sample_rate);
    warn_if_filter_cutoff_clamped(value.cutoff_hz, effective_max_cutoff_hz, path, diagnostics);
    CompiledProcessorKind::Filter(CompiledFilterProcessor {
        mode: value.mode,
        parameters: CompiledFilterParameters { cutoff, resonance },
        effective_max_cutoff_hz,
    })
}

fn warn_if_filter_cutoff_clamped(
    cutoff_hz: f32,
    effective_max_cutoff_hz: f32,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if cutoff_hz > effective_max_cutoff_hz {
        diagnostics.push(
            Diagnostic::warning(
                DiagnosticCode::FilterCutoffClamped,
                format!(
                    "cutoff exceeds the process-safe maximum and will be clamped to {effective_max_cutoff_hz:.3} Hz during DSP processing"
                ),
            )
            .with_path(format!("{path}.cutoff_hz")),
        );
    }
}

fn compile_ladder_filter_processor(
    value: &LadderFilterProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    let effective_max_cutoff_hz = effective_max_cutoff(sample_rate);
    warn_if_filter_cutoff_clamped(value.cutoff_hz, effective_max_cutoff_hz, path, diagnostics);
    CompiledProcessorKind::LadderFilter(CompiledLadderFilterProcessor {
        parameters: CompiledLadderFilterParameters {
            cutoff: processor_parameter_handle(catalog, placement, layer_id, &value.id, "cutoff"),
            resonance: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "resonance",
            ),
            drive: processor_parameter_handle(catalog, placement, layer_id, &value.id, "drive"),
        },
        effective_max_cutoff_hz,
        passband_compensation: value.passband_compensation,
        oversampling: value.oversampling,
    })
}

fn compile_drive_processor(
    value: &DriveProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
) -> CompiledProcessorKind {
    let amount = processor_parameter_handle(catalog, placement, layer_id, &value.id, "amount");
    let mix = processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix");
    CompiledProcessorKind::Drive(CompiledDriveProcessor {
        amount,
        mix,
        topology: value.topology,
        oversampling: value.oversampling,
        pre_high_pass_hz: value.pre_high_pass_hz,
        post_low_pass_hz: value.post_low_pass_hz,
    })
}

fn compile_eq_processor(
    value: &EqProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    validate_processor_frequency(
        value.high_frequency_hz,
        sample_rate,
        &format!("{path}.high_frequency_hz"),
        diagnostics,
    );
    let parameters = CompiledEqParameters {
        low_gain_db: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            &value.id,
            "low_gain_db",
        ),
        low_q: processor_parameter_handle(catalog, placement, layer_id, &value.id, "low_q"),
        mid_gain_db: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            &value.id,
            "mid_gain_db",
        ),
        high_gain_db: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            &value.id,
            "high_gain_db",
        ),
        high_q: processor_parameter_handle(catalog, placement, layer_id, &value.id, "high_q"),
    };
    CompiledProcessorKind::Eq(CompiledEqProcessor {
        low_frequency_hz: value.low_frequency_hz,
        mid_frequency_hz: value.mid_frequency_hz,
        mid_q: value.mid_q,
        high_frequency_hz: value.high_frequency_hz,
        high_pass_hz: value.high_pass_hz,
        high_pass_slope: value.high_pass_slope,
        low_pass_hz: value.low_pass_hz,
        low_pass_slope: value.low_pass_slope,
        parameters,
    })
}

fn compile_formant_processor(
    value: &FormantProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
) -> CompiledProcessorKind {
    let profiles = value
        .profiles
        .iter()
        .map(|profile| CompiledFormantProfile {
            id: profile.id.clone(),
            formants: std::array::from_fn(|index| {
                let band = profile
                    .formants
                    .get(index)
                    .expect("validated formant processor profile contains five bands");
                CompiledFormantBand {
                    frequency_hz: band.frequency_hz,
                    bandwidth_hz: band.bandwidth_hz,
                    gain_db: band.gain_db,
                }
            }),
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    CompiledProcessorKind::Formant(CompiledFormantProcessor {
        profiles,
        parameters: CompiledFormantProcessorParameters {
            vowel_position: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "vowel_position",
            ),
            formant_shift: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "formant_shift",
            ),
            throat: processor_parameter_handle(catalog, placement, layer_id, &value.id, "throat"),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        topology: value.topology,
    })
}

fn compile_resonator_processor(
    value: &ResonatorProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    validate_processor_frequency(
        value.frequency_hz,
        sample_rate,
        &format!("{path}.frequency_hz"),
        diagnostics,
    );
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let sample_rate = sample_rate as f32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_delay_frames = (sample_rate / 40.0).ceil() as usize + 4;
    let parameters = CompiledResonatorParameters {
        frequency_hz: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            &value.id,
            "frequency_hz",
        ),
        decay_seconds: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            &value.id,
            "decay_seconds",
        ),
        damping: processor_parameter_handle(catalog, placement, layer_id, &value.id, "damping"),
        mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
    };
    CompiledProcessorKind::Resonator(CompiledResonatorProcessor {
        parameters,
        max_delay_frames,
        sample_rate,
    })
}

fn compile_bitcrusher_processor(
    value: &BitcrusherProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
) -> CompiledProcessorKind {
    CompiledProcessorKind::Bitcrusher(CompiledBitcrusherProcessor {
        parameters: CompiledBitcrusherParameters {
            bit_depth: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "bit_depth",
            ),
            sample_rate_ratio: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "sample_rate_ratio",
            ),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        dither: value.dither,
        post_filter_hz: value.post_filter_hz,
    })
}

fn compile_chorus_processor(
    value: &ChorusProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let sample_rate_f32 = sample_rate as f32;
    let center_frames = value.delay_ms * sample_rate_f32 / 1_000.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_delay_frames = (center_frames * (1.15 + 0.45) + 8.0).ceil() as usize;
    let parameters = modulation_delay_parameters(placement, layer_id, &value.id, catalog);
    if max_delay_frames == 0 || !center_frames.is_finite() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "modulation delay length cannot be represented",
            )
            .with_path(format!("{path}.delay_ms")),
        );
    }
    CompiledProcessorKind::Chorus(CompiledChorusProcessor {
        delay_frames: center_frames,
        max_delay_frames: max_delay_frames.max(1),
        sample_rate: sample_rate_f32,
        parameters,
    })
}

fn compile_flanger_processor(
    value: &FlangerProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let sample_rate_f32 = sample_rate as f32;
    let center_frames = value.delay_ms * sample_rate_f32 / 1_000.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_delay_frames = (center_frames * 1.95 + 12.0).ceil() as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let dry_delay_frames = if value.through_zero {
        center_frames.round().max(4.0) as usize
    } else {
        0
    };
    let parameters = modulation_delay_parameters(placement, layer_id, &value.id, catalog);
    if max_delay_frames == 0 || !center_frames.is_finite() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "modulation delay length cannot be represented",
            )
            .with_path(format!("{path}.delay_ms")),
        );
    }
    CompiledProcessorKind::Flanger(CompiledFlangerProcessor {
        delay_frames: center_frames,
        max_delay_frames: max_delay_frames.max(1),
        sample_rate: sample_rate_f32,
        through_zero: value.through_zero,
        dry_delay_frames,
        latency_frames: dry_delay_frames,
        parameters,
    })
}

fn modulation_delay_parameters(
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    processor_id: &str,
    catalog: &ParameterCatalog,
) -> CompiledModulationDelayParameters {
    CompiledModulationDelayParameters {
        rate_hz: processor_parameter_handle(catalog, placement, layer_id, processor_id, "rate_hz"),
        depth: processor_parameter_handle(catalog, placement, layer_id, processor_id, "depth"),
        feedback: processor_parameter_handle(
            catalog,
            placement,
            layer_id,
            processor_id,
            "feedback",
        ),
        width: processor_parameter_handle(catalog, placement, layer_id, processor_id, "width"),
        mix: processor_parameter_handle(catalog, placement, layer_id, processor_id, "mix"),
    }
}

fn compile_phaser_processor(
    value: &PhaserProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    _path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    _diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    CompiledProcessorKind::Phaser(CompiledPhaserProcessor {
        stages: value.stages,
        center_hz: value.center_hz,
        sweep_octaves: value.sweep_octaves,
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        sample_rate: sample_rate as f32,
        parameters: CompiledPhaserParameters {
            rate_hz: processor_parameter_handle(catalog, placement, layer_id, &value.id, "rate_hz"),
            depth: processor_parameter_handle(catalog, placement, layer_id, &value.id, "depth"),
            feedback: processor_parameter_handle(
                catalog, placement, layer_id, &value.id, "feedback",
            ),
            width: processor_parameter_handle(catalog, placement, layer_id, &value.id, "width"),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
    })
}

fn compile_frequency_shifter_processor(
    value: &FrequencyShifterProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    _path: &str,
    catalog: &ParameterCatalog,
    _sample_rate: f64,
    _diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    CompiledProcessorKind::FrequencyShifter(CompiledFrequencyShifterProcessor {
        parameters: CompiledFrequencyShifterParameters {
            shift_hz: processor_parameter_handle(
                catalog, placement, layer_id, &value.id, "shift_hz",
            ),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        stereo_mode: value.stereo_mode,
        latency_frames: FREQUENCY_SHIFTER_LATENCY_FRAMES,
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_compressor_processor(
    value: &CompressorProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    let attack_seconds = value.attack_ms / 1_000.0;
    let release_seconds = value.release_ms / 1_000.0;
    if value.sidechain_hpf_hz > 0.0 {
        validate_processor_frequency(
            value.sidechain_hpf_hz,
            sample_rate,
            &format!("{path}.sidechain_hpf_hz"),
            diagnostics,
        );
    }
    CompiledProcessorKind::Compressor(CompiledCompressorProcessor {
        attack_coeff: time_constant_coefficient(attack_seconds, sample_rate),
        release_coeff: time_constant_coefficient(release_seconds, sample_rate),
        release_fast_coeff: time_constant_coefficient(
            (release_seconds * 0.25).max(0.005),
            sample_rate,
        ),
        release_slow_coeff: time_constant_coefficient(
            (release_seconds * 2.0).min(4.0),
            sample_rate,
        ),
        program_coeff: time_constant_coefficient(0.200, sample_rate),
        auto_release: value.auto_release,
        knee_db: value.knee_db,
        detection_mode: compile_compressor_detection_mode(value.detection_mode),
        rms_coeff: time_constant_coefficient(value.rms_window_ms / 1_000.0, sample_rate),
        sidechain_hpf: (value.sidechain_hpf_hz > 0.0)
            .then(|| CompiledTptHpf::butterworth(value.sidechain_hpf_hz, sample_rate)),
        stereo_link: value.stereo_link,
        detector: compile_detector(value.detector),
        external_input_alignment_frames: 0,
        parameters: CompiledCompressorParameters {
            threshold_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "threshold_db",
            ),
            ratio: processor_parameter_handle(catalog, placement, layer_id, &value.id, "ratio"),
            makeup_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "makeup_gain_db",
            ),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
    })
}

fn compile_limiter_processor(
    value: &LimiterProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
    sample_rate: f64,
) -> CompiledProcessorKind {
    let lookahead_frames = duration_to_frames(value.lookahead_ms / 1_000.0, sample_rate).max(1);
    let true_peak = value.true_peak;
    let release_seconds = value.release_ms / 1_000.0;
    CompiledProcessorKind::Limiter(CompiledLimiterProcessor {
        lookahead_frames,
        true_peak,
        latency_frames: lookahead_frames
            + if true_peak {
                TRUE_PEAK_GROUP_DELAY_FRAMES
            } else {
                0
            },
        hold_frames: duration_to_frames(value.hold_ms / 1_000.0, sample_rate),
        release_fast_coeff: time_constant_coefficient(
            (release_seconds * 0.25).clamp(0.005, 0.030),
            sample_rate,
        ),
        release_slow_coeff: time_constant_coefficient(release_seconds, sample_rate),
        program_coeff: time_constant_coefficient(0.250, sample_rate),
        parameters: CompiledLimiterParameters {
            ceiling_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "ceiling_db",
            ),
            input_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "input_gain_db",
            ),
        },
    })
}

pub(crate) fn time_constant_coefficient(seconds: f32, sample_rate: f64) -> f32 {
    let denominator = f64::from(seconds.max(f32::MIN_POSITIVE)) * sample_rate;
    #[allow(clippy::cast_possible_truncation)]
    {
        (-1.0 / denominator).exp() as f32
    }
}

fn validate_processor_frequency(
    frequency_hz: f32,
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let limit = (sample_rate * 0.45) as f32;
    if !frequency_hz.is_finite() || frequency_hz >= limit {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                format!("processor frequency must be below {limit:.3} Hz at this sample rate"),
            )
            .with_path(path),
        );
    }
}

fn compile_delay_processor(
    value: &DelayProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let sample_rate_f32 = sample_rate as f32;
    let feedback = processor_parameter_handle(catalog, placement, layer_id, &value.id, "feedback");
    let mix = processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix");
    let time = compile_delay_time(value.time, path, diagnostics);
    let taps = value
        .taps
        .iter()
        .enumerate()
        .map(|(index, tap)| CompiledDelayTap {
            time: compile_delay_time(tap.time, &format!("{path}.taps[{index}]"), diagnostics),
            gain_linear: db_to_linear(tap.gain_db),
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let energy = 1.0
        + taps
            .iter()
            .map(|tap| tap.gain_linear * tap.gain_linear)
            .sum::<f32>();
    let wet_normalization = if energy.is_finite() && energy > 0.0 {
        1.0 / energy.sqrt()
    } else {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "delay tap normalization is not finite",
            )
            .with_path(format!("{path}.taps")),
        );
        1.0
    };
    let max_delay_frames = processor_seconds_to_frames(
        MAX_DELAY_RUNTIME_SECONDS,
        sample_rate,
        &format!("{path}.time.value"),
        diagnostics,
        1,
    );
    CompiledProcessorKind::Delay(CompiledDelayProcessor {
        time,
        feedback_mode: value.feedback_mode,
        taps,
        max_delay_frames,
        wet_normalization,
        low_pass_coeff: one_pole_coeff(value.low_pass_hz, sample_rate_f32),
        high_pass_coeff: one_pole_coeff(value.high_pass_hz, sample_rate_f32),
        drive: value.drive,
        modulation: value.modulation,
        feedback,
        mix,
    })
}

fn compile_delay_time(
    value: DelayTimeDefinition,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledDelayTime {
    if !value.value.is_finite() || value.value <= 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "delay time must be finite and positive",
            )
            .with_path(format!("{path}.time.value")),
        );
    }
    match value.unit {
        DelayTimeUnit::Seconds => CompiledDelayTime::Seconds(f64::from(value.value)),
        DelayTimeUnit::Beats => CompiledDelayTime::Beats(f64::from(value.value)),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_convolution_processor(
    value: &ConvolutionProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    definition_base_dir: &Path,
    ir_cache: &mut HashMap<AssetCacheKey, Result<PreparedConvolutionAsset, AssetError>>,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    let prepared_ir = match prepare_cached_convolution_asset(
        &value.ir,
        definition_base_dir,
        sample_rate,
        ir_cache,
    ) {
        Ok(asset) => match prepare_convolution_ir(&asset) {
            Ok(ir) => Arc::new(ir),
            Err(error) => {
                diagnostics.push(
                    Diagnostic::error(DiagnosticCode::CompileError, error)
                        .with_path(format!("{path}.ir")),
                );
                Arc::new(PreparedConvolutionIr::empty(sample_rate))
            }
        },
        Err(error) => {
            let (code, message) = asset_diagnostic(&error);
            diagnostics.push(
                Diagnostic::error(code, message)
                    .with_path(format!("{path}.ir.path"))
                    .with_detail(error.to_string()),
            );
            Arc::new(PreparedConvolutionIr::empty(sample_rate))
        }
    };
    CompiledProcessorKind::Convolution(CompiledConvolutionProcessor {
        prepared_ir,
        asset_path: value.ir.path.clone(),
        asset_sha256_specified: value.ir.sha256.is_some(),
        parameters: CompiledConvolutionParameters {
            gain_db: processor_parameter_handle(catalog, placement, layer_id, &value.id, "gain_db"),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        latency_frames: CONVOLUTION_LATENCY_FRAMES,
    })
}

fn compile_gate_processor(
    value: &GateProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
    sample_rate: f64,
) -> CompiledProcessorKind {
    CompiledProcessorKind::Gate(CompiledGateProcessor {
        hysteresis_db: value.hysteresis_db,
        detector_attack_coeff: time_constant_coefficient(0.001, sample_rate),
        detector_release_coeff: time_constant_coefficient(0.020, sample_rate),
        attack_coeff: time_constant_coefficient(value.attack_ms / 1_000.0, sample_rate),
        hold_frames: duration_to_frames(value.hold_ms / 1_000.0, sample_rate),
        release_coeff: time_constant_coefficient(value.release_ms / 1_000.0, sample_rate),
        detector: compile_detector(value.detector),
        latency_frames: duration_to_frames(value.lookahead_ms / 1_000.0, sample_rate),
        external_input_alignment_frames: 0,
        parameters: CompiledGateParameters {
            threshold_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "threshold_db",
            ),
            range_db: processor_parameter_handle(
                catalog, placement, layer_id, &value.id, "range_db",
            ),
        },
    })
}

fn compile_detector(detector: DynamicsDetectorDefinition) -> CompiledDynamicsDetector {
    match detector {
        DynamicsDetectorDefinition::SelfSignal => CompiledDynamicsDetector::SelfSignal,
        DynamicsDetectorDefinition::ExternalAudio => CompiledDynamicsDetector::ExternalAudio,
    }
}

fn compile_compressor_detection_mode(
    mode: CompressorDetectionMode,
) -> CompiledCompressorDetectionMode {
    match mode {
        CompressorDetectionMode::Peak => CompiledCompressorDetectionMode::Peak,
        CompressorDetectionMode::Rms => CompiledCompressorDetectionMode::Rms,
        CompressorDetectionMode::PeakRms => CompiledCompressorDetectionMode::PeakRms,
    }
}

fn compile_envelope_detection_mode(mode: EnvelopeDetectionMode) -> CompiledEnvelopeDetectionMode {
    match mode {
        EnvelopeDetectionMode::Peak => CompiledEnvelopeDetectionMode::Peak,
        EnvelopeDetectionMode::Rms => CompiledEnvelopeDetectionMode::Rms,
    }
}

fn compile_vocoder_processor(
    value: &VocoderProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
    sample_rate: f64,
) -> CompiledProcessorKind {
    CompiledProcessorKind::Vocoder(CompiledVocoderProcessor {
        attack_coeff: time_constant_coefficient(value.attack_ms / 1_000.0, sample_rate),
        release_coeff: time_constant_coefficient(value.release_ms / 1_000.0, sample_rate),
        unvoiced_mix: value.unvoiced_mix,
        parameters: CompiledVocoderParameters {
            modulator_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "modulator_gain_db",
            ),
            output_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "output_gain_db",
            ),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        external_input_alignment_frames: 0,
    })
}

fn compile_envelope_transfer_processor(
    value: &EnvelopeTransferProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
    sample_rate: f64,
) -> CompiledProcessorKind {
    CompiledProcessorKind::EnvelopeTransfer(CompiledEnvelopeTransferProcessor {
        attack_coeff: time_constant_coefficient(value.attack_ms / 1_000.0, sample_rate),
        release_coeff: time_constant_coefficient(value.release_ms / 1_000.0, sample_rate),
        detection_mode: compile_envelope_detection_mode(value.detection_mode),
        rms_coeff: time_constant_coefficient(value.rms_window_ms / 1_000.0, sample_rate),
        curve: value.curve,
        parameters: CompiledEnvelopeTransferParameters {
            input_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "input_gain_db",
            ),
            floor_db: processor_parameter_handle(
                catalog, placement, layer_id, &value.id, "floor_db",
            ),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
        external_input_alignment_frames: 0,
    })
}

fn compile_spectral_morph_processor(
    value: &SpectralMorphProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
) -> CompiledProcessorKind {
    CompiledProcessorKind::SpectralMorph(CompiledSpectralMorphProcessor {
        parameters: CompiledSpectralMorphParameters {
            morph: processor_parameter_handle(catalog, placement, layer_id, &value.id, "morph"),
            output_gain_db: processor_parameter_handle(
                catalog,
                placement,
                layer_id,
                &value.id,
                "output_gain_db",
            ),
        },
        external_input_alignment_frames: 0,
    })
}

fn compile_transient_shaper_processor(
    value: &TransientShaperProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    catalog: &ParameterCatalog,
    sample_rate: f64,
) -> CompiledProcessorKind {
    CompiledProcessorKind::TransientShaper(CompiledTransientShaperProcessor {
        fast_attack_coeff: time_constant_coefficient(0.001, sample_rate),
        fast_release_coeff: time_constant_coefficient(0.020, sample_rate),
        slow_attack_coeff: time_constant_coefficient(0.020, sample_rate),
        slow_release_coeff: time_constant_coefficient(0.200, sample_rate),
        gain_smooth_coeff: time_constant_coefficient(0.0015, sample_rate),
        parameters: CompiledTransientShaperParameters {
            attack: processor_parameter_handle(catalog, placement, layer_id, &value.id, "attack"),
            sustain: processor_parameter_handle(catalog, placement, layer_id, &value.id, "sustain"),
            mix: processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix"),
        },
    })
}

fn duration_to_frames(seconds: f32, sample_rate: f64) -> usize {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        (f64::from(seconds) * sample_rate).round().max(0.0) as usize
    }
}

#[allow(clippy::too_many_lines)]
fn compile_reverb_processor(
    value: &ReverbProcessorDefinition,
    placement: ProcessorPlacement,
    layer_id: Option<&str>,
    path: &str,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledProcessorKind {
    let decay = processor_parameter_handle(catalog, placement, layer_id, &value.id, "decay");
    let damping = processor_parameter_handle(catalog, placement, layer_id, &value.id, "damping");
    let width = processor_parameter_handle(catalog, placement, layer_id, &value.id, "width");
    let mix = processor_parameter_handle(catalog, placement, layer_id, &value.id, "mix");
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let sample_rate_f32 = sample_rate as f32;
    let pre_delay_frames = processor_seconds_to_frames(
        value.pre_delay_seconds,
        sample_rate,
        &format!("{path}.pre_delay_seconds"),
        diagnostics,
        0,
    );
    let er_left_taps = scale_early_reflection_taps(
        [
            (4.3, 0.84, false),
            (11.7, -0.71, true),
            (19.1, 0.62, false),
            (27.9, -0.53, true),
            (36.7, 0.45, false),
            (47.3, -0.38, true),
        ],
        sample_rate,
        &format!("{path}.er_left_taps"),
        diagnostics,
    );
    let er_right_taps = scale_early_reflection_taps(
        [
            (5.1, 0.84, false),
            (13.1, -0.71, true),
            (21.3, 0.62, false),
            (30.7, -0.53, true),
            (40.1, 0.45, false),
            (50.9, -0.38, true),
        ],
        sample_rate,
        &format!("{path}.er_right_taps"),
        diagnostics,
    );
    let er_energy = er_left_taps
        .iter()
        .map(|tap| tap.gain * tap.gain)
        .sum::<f32>();
    let er_normalization = 1.0 / er_energy.sqrt();
    let input_diffusion_left = scale_reverb_lengths(
        [142.0, 107.0, 379.0, 277.0],
        sample_rate,
        &format!("{path}.input_diffusion_left"),
        diagnostics,
    );
    let input_diffusion_right = scale_reverb_lengths(
        [149.0, 113.0, 383.0, 281.0],
        sample_rate,
        &format!("{path}.input_diffusion_right"),
        diagnostics,
    );
    let topology = match value.topology {
        ReverbTopology::Plate => {
            let tank_left_lengths = scale_reverb_lengths(
                [672.0, 4_453.0, 1_800.0, 3_720.0],
                sample_rate,
                &format!("{path}.tank_left"),
                diagnostics,
            );
            let tank_right_lengths = scale_reverb_lengths(
                [908.0, 4_217.0, 2_656.0, 3_163.0],
                sample_rate,
                &format!("{path}.tank_right"),
                diagnostics,
            );
            let left_output_taps = scale_reverb_taps(
                [
                    (ReverbTapSource::RightLongDelay, 266.0, 1),
                    (ReverbTapSource::RightLongDelay, 2_974.0, 1),
                    (ReverbTapSource::RightTankAllpass, 1_913.0, -1),
                    (ReverbTapSource::RightOutputDelay, 1_996.0, 1),
                    (ReverbTapSource::LeftLongDelay, 1_990.0, -1),
                    (ReverbTapSource::LeftTankAllpass, 187.0, -1),
                    (ReverbTapSource::LeftOutputDelay, 1_066.0, -1),
                ],
                sample_rate,
                &format!("{path}.left_output_taps"),
                diagnostics,
            );
            let right_output_taps = scale_reverb_taps(
                [
                    (ReverbTapSource::LeftLongDelay, 353.0, 1),
                    (ReverbTapSource::LeftLongDelay, 3_627.0, 1),
                    (ReverbTapSource::LeftTankAllpass, 1_228.0, -1),
                    (ReverbTapSource::LeftOutputDelay, 2_673.0, 1),
                    (ReverbTapSource::RightLongDelay, 2_111.0, -1),
                    (ReverbTapSource::RightTankAllpass, 335.0, -1),
                    (ReverbTapSource::RightOutputDelay, 121.0, -1),
                ],
                sample_rate,
                &format!("{path}.right_output_taps"),
                diagnostics,
            );
            let primary_excursion = scale_reverb_excursion(
                16.0,
                sample_rate,
                &format!("{path}.primary_excursion"),
                diagnostics,
            );
            let secondary_excursion = scale_reverb_excursion(
                4.0,
                sample_rate,
                &format!("{path}.secondary_excursion"),
                diagnostics,
            );
            CompiledReverbTopology::Plate {
                input_diffusion_left,
                input_diffusion_right,
                tank_left_lengths,
                tank_right_lengths,
                left_output_taps,
                right_output_taps,
                lfo_increments: [0.67_f32, 0.83, 1.13, 1.37]
                    .map(|frequency| frequency / sample_rate_f32),
                primary_excursion,
                secondary_excursion,
            }
        }
        ReverbTopology::Hall => {
            let delay_lengths = scale_hall_lengths(sample_rate);
            CompiledReverbTopology::Hall {
                input_diffusion_left,
                input_diffusion_right,
                delay_lengths,
                lfo_increments: [0.43_f32, 0.53, 0.61, 0.71, 0.79, 0.89, 0.97, 1.07]
                    .map(|frequency| frequency / sample_rate_f32),
                modulation_excursion: 12.0 * sample_rate_f32 / 48_000.0,
                reference_delay_frames: 2_400.0 * sample_rate_f32 / 48_000.0,
            }
        }
    };
    CompiledProcessorKind::Reverb(CompiledReverbProcessor {
        sample_rate: sample_rate_f32,
        pre_delay_frames,
        input_bandwidth_coeff: one_pole_coeff(12_000.0, sample_rate_f32),
        low_cut_coeff: one_pole_coeff(value.low_cut_hz, sample_rate_f32),
        early_reflections_mix: value.early_reflections_mix,
        er_left_taps,
        er_right_taps,
        er_normalization,
        decay,
        damping,
        width,
        mix,
        topology,
    })
}

fn scale_early_reflection_taps<const N: usize>(
    reference_taps: [(f64, f32, bool); N],
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> [ReverbEarlyTap; N] {
    std::array::from_fn(|index| {
        let (milliseconds, gain, cross_channel) = reference_taps[index];
        let frames = milliseconds / 1_000.0 * sample_rate;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let delay_frames = if frames.is_finite() && frames >= 1.0 {
            frames.round() as usize
        } else {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::CompileError,
                    "reverb early-reflection delay is not finite",
                )
                .with_path(format!("{path}[{index}]")),
            );
            1
        };
        ReverbEarlyTap {
            delay_frames,
            gain,
            cross_channel,
        }
    })
}

fn processor_seconds_to_frames(
    seconds: f32,
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
    minimum_frames: usize,
) -> usize {
    let frames = (f64::from(seconds) * sample_rate).round();
    #[allow(clippy::cast_precision_loss)]
    let max_usize = usize::MAX as f64;
    if !frames.is_finite() || frames < 0.0 || frames > max_usize {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "processor duration does not fit in the process frame counter",
            )
            .with_path(path),
        );
        return 1;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    {
        frames.max(minimum_frames as f64) as usize
    }
}

fn scale_reverb_lengths<const N: usize>(
    reference_lengths: [f64; N],
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> [usize; N] {
    let mut result = [1_usize; N];
    for (index, reference) in reference_lengths.into_iter().enumerate() {
        let seconds = reference / 29_761.0;
        let frames = (seconds * sample_rate).round();
        #[allow(clippy::cast_precision_loss)]
        let max_usize = usize::MAX as f64;
        if !frames.is_finite() || frames < 1.0 || frames > max_usize {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::CompileError,
                    "reverb delay length does not fit in the process frame counter",
                )
                .with_path(format!("{path}[{index}]")),
            );
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            result[index] = frames as usize;
        }
    }
    result
}

fn scale_reverb_taps<const N: usize>(
    reference_taps: [(ReverbTapSource, f64, i8); N],
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> [ReverbOutputTap; N] {
    let reference_lengths: [f64; N] = std::array::from_fn(|index| reference_taps[index].1);
    let lengths = scale_reverb_lengths(reference_lengths, sample_rate, path, diagnostics);
    std::array::from_fn(|index| {
        let (source, _, sign) = reference_taps[index];
        ReverbOutputTap {
            source,
            delay_frames: lengths[index],
            sign,
        }
    })
}

fn scale_reverb_excursion(
    reference_frames: f64,
    sample_rate: f64,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> f32 {
    let frames = reference_frames / 29_761.0 * sample_rate;
    if !frames.is_finite() || frames <= 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "reverb modulation excursion is not finite",
            )
            .with_path(path),
        );
        return 1.0;
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        frames as f32
    }
}

fn scale_hall_lengths(sample_rate: f64) -> [usize; 8] {
    [
        1_499.0, 1_789.0, 2_089.0, 2_411.0, 2_749.0, 3_109.0, 3_491.0, 3_889.0,
    ]
    .map(|reference| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            (reference * sample_rate / 48_000.0).round().max(16.0) as usize
        }
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{context, definition};
    use super::{CompiledProcessorKind, FREQUENCY_SHIFTER_LATENCY_FRAMES};
    use crate::compiler::{CompileContext, compile_instrument};
    use crate::render::{RenderRequest, render_instrument};
    use sonalloy_runtime::process::{ProcessEventKind, ProcessSpec, ScheduledEvent};
    use sonalloy_schema::definition::ProcessorDefinition;
    use sonalloy_schema::definition::{
        AssetReference, ConvolutionProcessorDefinition, DelayFeedbackMode,
        DelayProcessorDefinition, DelayTimeDefinition, DelayTimeUnit,
        FrequencyShifterProcessorDefinition, GateProcessorDefinition,
        LadderFilterProcessorDefinition, ModulationCurve, ReverbProcessorDefinition,
        TransientShaperProcessorDefinition,
    };
    use sonalloy_schema::diagnostics::DiagnosticCode;
    use sonalloy_schema::diagnostics::DiagnosticSeverity;

    #[test]
    fn processor_chains_compile_in_definition_order() {
        let mut source = definition();
        source.layers[0].processors = vec![
            ProcessorDefinition::Filter(sonalloy_schema::definition::FilterProcessorDefinition {
                id: "layer_tone".to_owned(),
                mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
                cutoff_hz: 8_000.0,
                resonance: 0.1,
            }),
            ProcessorDefinition::Drive(sonalloy_schema::definition::DriveProcessorDefinition {
                id: "layer_drive".to_owned(),
                amount: 0.2,
                mix: 0.4,
                topology: sonalloy_schema::definition::DriveTopologyDefinition::default(),
                oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            }),
        ];
        source.voice_processors.push(ProcessorDefinition::Drive(
            sonalloy_schema::definition::DriveProcessorDefinition {
                id: "glue".to_owned(),
                amount: 0.1,
                mix: 0.2,
                topology: sonalloy_schema::definition::DriveTopologyDefinition::default(),
                oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            },
        ));
        source.global_processors.push(ProcessorDefinition::Delay(
            sonalloy_schema::definition::DelayProcessorDefinition {
                id: "echo".to_owned(),
                time: sonalloy_schema::definition::DelayTimeDefinition {
                    value: 0.2,
                    unit: sonalloy_schema::definition::DelayTimeUnit::Seconds,
                },
                feedback_mode: sonalloy_schema::definition::DelayFeedbackMode::Stereo,
                feedback: 0.3,
                taps: vec![],
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.15,
            },
        ));

        let result = compile_instrument(&source, &context());
        let compiled = result.instrument.expect("processor chains compile");

        assert_eq!(compiled.layers[0].processors.len(), 2);
        assert_eq!(compiled.layers[0].processors[0].id, "layer_tone");
        assert_eq!(compiled.layers[0].processors[1].id, "layer_drive");
        assert_eq!(compiled.voice_processors[0].id, "glue");
        assert_eq!(compiled.global_processors[0].id, "echo");
        assert_eq!(
            compiled.parameters().last().expect("delay mix").id,
            "global.processor.echo.mix"
        );
    }

    #[test]
    fn extended_processors_compile_with_parameter_handles_and_fixed_latency() {
        let mut source = definition();
        source.layers[0]
            .processors
            .push(ProcessorDefinition::LadderFilter(
                LadderFilterProcessorDefinition {
                    id: "ladder".to_owned(),
                    cutoff_hz: 850.0,
                    resonance: 0.7,
                    drive: 0.3,
                    passband_compensation: 0.5,
                    oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(
                    ),
                },
            ));
        source.voice_processors = vec![
            ProcessorDefinition::Gate(GateProcessorDefinition {
                id: "gate".to_owned(),
                threshold_db: -35.0,
                hysteresis_db: 4.0,
                attack_ms: 2.0,
                hold_ms: 35.0,
                release_ms: 90.0,
                range_db: -72.0,
                detector: sonalloy_schema::definition::DynamicsDetectorDefinition::SelfSignal,
                lookahead_ms: 2.0,
            }),
            ProcessorDefinition::TransientShaper(TransientShaperProcessorDefinition {
                id: "shape".to_owned(),
                attack: 0.5,
                sustain: -0.3,
                mix: 1.0,
            }),
        ];
        source.global_processors = vec![
            ProcessorDefinition::FrequencyShifter(FrequencyShifterProcessorDefinition {
                id: "shift".to_owned(),
                shift_hz: 420.0,
                stereo_mode: sonalloy_schema::definition::FrequencyShifterStereoMode::Linked,
                mix: 0.7,
            }),
            ProcessorDefinition::Delay(DelayProcessorDefinition {
                id: "echo".to_owned(),
                time: DelayTimeDefinition {
                    value: 0.75,
                    unit: DelayTimeUnit::Beats,
                },
                feedback_mode: DelayFeedbackMode::PingPong,
                feedback: 0.45,
                taps: vec![],
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.35,
            }),
        ];

        let result = compile_instrument(&source, &context());
        let compiled = result.instrument.expect("extended processors compile");

        assert_eq!(result.diagnostics, Vec::new());
        assert_eq!(compiled.layer_alignment_latency_frames, 0);
        assert!(matches!(
            compiled.layers[0].processors[0].processor,
            CompiledProcessorKind::LadderFilter(_)
        ));
        let CompiledProcessorKind::Gate(gate) = &compiled.voice_processors[0].processor else {
            panic!("voice processor must be a gate");
        };
        assert_eq!(gate.latency_frames, 96);
        assert_eq!(
            compiled.reported_latency_frames,
            FREQUENCY_SHIFTER_LATENCY_FRAMES + gate.latency_frames
        );
        assert!(matches!(
            compiled.voice_processors[1].processor,
            CompiledProcessorKind::TransientShaper(_)
        ));
        let CompiledProcessorKind::FrequencyShifter(shifter) =
            &compiled.global_processors[0].processor
        else {
            panic!("global processor must be a frequency shifter");
        };
        assert_eq!(
            compiled
                .parameter_handle("global.processor.shift.shift_hz")
                .expect("frequency shift handle")
                .index(),
            shifter.parameters.shift_hz.index()
        );
    }

    #[test]
    fn missing_convolution_ir_is_a_compile_error() {
        let mut source = definition();
        source
            .global_processors
            .push(ProcessorDefinition::Convolution(
                ConvolutionProcessorDefinition {
                    id: "body".to_owned(),
                    ir: AssetReference {
                        path: "missing-body.wav".to_owned(),
                        sha256: None,
                    },
                    gain_db: 0.0,
                    mix: 1.0,
                },
            ));

        let result = compile_instrument(&source, &context());

        assert!(result.instrument.is_none());
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == DiagnosticSeverity::Error
                && diagnostic.path.as_deref() == Some("global_processors[0].ir.path")
        }));
    }

    #[test]
    fn reverb_compiles_and_renders_a_finite_tail() {
        let mut source = definition();
        source
            .global_processors
            .push(ProcessorDefinition::Reverb(ReverbProcessorDefinition {
                id: "space".to_owned(),
                pre_delay_seconds: 0.0,
                decay: 0.5,
                damping: 0.2,
                width: 1.0,
                topology: sonalloy_schema::definition::ReverbTopology::Plate,
                low_cut_hz: 100.0,
                early_reflections_mix: 0.25,
                mix: 0.3,
            }));
        let context = CompileContext {
            process_spec: ProcessSpec::new(29_761.0, 257, 0, 2).expect("valid spec"),
            ..context()
        };

        let result = compile_instrument(&source, &context);
        let compiled = result.instrument.expect("reverb compiles");
        assert_eq!(result.diagnostics, Vec::new());
        assert!(matches!(
            &compiled.global_processors[0].processor,
            CompiledProcessorKind::Reverb(_)
        ));
        assert!(
            compiled
                .parameter_handle("global.processor.space.decay")
                .is_some()
        );

        let audio = render_instrument(
            &compiled,
            RenderRequest {
                sample_rate: 29_761.0,
                block_size: 257,
                duration_frames: 4_096,
                tail_frames: 4_096,
            },
            &[
                ScheduledEvent {
                    absolute_frame: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 1,
                        note_number: 60,
                        velocity: 100,
                    },
                },
                ScheduledEvent {
                    absolute_frame: 256,
                    kind: ProcessEventKind::NoteOff { note_id: 1 },
                },
            ],
        )
        .expect("reverb renders");
        assert_eq!(audio.channels.len(), 2);
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 1.0e-5)
        );
    }

    #[test]
    fn voice_sources_cannot_target_global_processors() {
        let mut source = definition();
        source.global_processors.push(ProcessorDefinition::Drive(
            sonalloy_schema::definition::DriveProcessorDefinition {
                id: "master_drive".to_owned(),
                amount: 0.1,
                mix: 0.2,
                topology: sonalloy_schema::definition::DriveTopologyDefinition::default(),
                oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            },
        ));
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![],
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "velocity".to_owned(),
                target: "global.processor.master_drive.mix".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 0.2,
                    unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                },
                curve: ModulationCurve::Linear,
                depth_control: None,
            }],
        });

        let result = compile_instrument(&source, &context());

        assert!(result.instrument.is_none());
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::GlobalRouteScopeInvalid
                && diagnostic.path.as_deref() == Some("modulation.routes[0].source")
        }));
    }
}
