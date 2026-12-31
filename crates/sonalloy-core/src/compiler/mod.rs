use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod generator;
mod modulation;
mod processor;
pub(crate) mod wavetable;

use sonalloy_runtime::audio::PreparedConvolutionAsset;
use sonalloy_runtime::dsp::db_to_linear;
use sonalloy_runtime::ir::{
    BASIC_FREQUENCY_LIMIT_RATIO, CompiledAdsr, CompiledAnalogDrift, CompiledChokeGroups,
    CompiledDynamicsDetector, CompiledExternalAudioInput, CompiledInstrument, CompiledLayer,
    CompiledLayerParameters, CompiledLayerTrigger, CompiledMetadata, CompiledPerformance,
    CompiledPerformanceMode, CompiledProcessor, CompiledProcessorKind, CompiledRoute,
    CompiledSourceRef, CompiledVector, CompiledVoiceStealing, PHYSICAL_FREQUENCY_LIMIT_RATIO,
    effective_max_frequency, source_id_hash,
};
use sonalloy_runtime::process::ProcessSpec;
use sonalloy_schema::definition::{
    AdsrDefinition, AnalogDriftDefinition, AssetReference, DEFAULT_DECLICK_FLOOR_SECONDS,
    InstrumentDefinition, PolyphonyHeadroomMode, VectorDefinition, VoiceStealingDefinition,
};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode, DiagnosticSeverity};
use sonalloy_schema::parameter::{ParameterCatalog, layer_parameter_id};

use crate::asset::{
    AssetError, PreparedAsset, prepare_asset, prepare_convolution_asset, resolved_asset_path,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AssetCacheKey {
    path: PathBuf,
    sha256: Option<String>,
    sample_rate_bits: u64,
}

pub(crate) fn prepare_cached_asset(
    reference: &AssetReference,
    definition_base_dir: &Path,
    sample_rate: f64,
    asset_cache: &mut HashMap<AssetCacheKey, Result<PreparedAsset, AssetError>>,
) -> Result<PreparedAsset, AssetError> {
    prepare_cached(
        reference,
        definition_base_dir,
        sample_rate,
        asset_cache,
        prepare_asset,
    )
}

pub(crate) fn prepare_cached_convolution_asset(
    reference: &AssetReference,
    definition_base_dir: &Path,
    sample_rate: f64,
    ir_cache: &mut HashMap<AssetCacheKey, Result<PreparedConvolutionAsset, AssetError>>,
) -> Result<PreparedConvolutionAsset, AssetError> {
    prepare_cached(
        reference,
        definition_base_dir,
        sample_rate,
        ir_cache,
        prepare_convolution_asset,
    )
}

fn prepare_cached<T: Clone>(
    reference: &AssetReference,
    definition_base_dir: &Path,
    sample_rate: f64,
    cache: &mut HashMap<AssetCacheKey, Result<T, AssetError>>,
    load: fn(&AssetReference, &Path, f64) -> Result<T, AssetError>,
) -> Result<T, AssetError> {
    let key = asset_cache_key(reference, definition_base_dir, sample_rate);
    if let Some(result) = cache.get(&key) {
        return result.clone();
    }
    let result = load(reference, definition_base_dir, sample_rate);
    cache.insert(key, result.clone());
    result
}

fn asset_cache_key(
    reference: &AssetReference,
    definition_base_dir: &Path,
    sample_rate: f64,
) -> AssetCacheKey {
    let resolved = resolved_asset_path(definition_base_dir, &reference.path);
    let path = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    AssetCacheKey {
        path,
        sha256: reference
            .sha256
            .as_ref()
            .map(|value| value.to_ascii_lowercase()),
        sample_rate_bits: sample_rate.to_bits(),
    }
}

/// Input required to compile a Definition for one engine configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CompileContext {
    /// Directory used to resolve referenced assets.
    pub definition_base_dir: PathBuf,
    /// Engine sample rate and block configuration.
    pub process_spec: ProcessSpec,
}

/// Result of compiling an instrument.
#[derive(Debug, Clone)]
pub struct CompileResult {
    /// Immutable compiled instrument when no error diagnostics were produced.
    pub instrument: Option<Arc<CompiledInstrument>>,
    /// Errors and warnings collected during compilation.
    pub diagnostics: Vec<Diagnostic>,
}

/// Compile a validated Definition for a process configuration.
///
/// # Panics
///
/// Panics only if the parameter catalog does not contain a parameter generated
/// from the same Definition. Validation and catalog construction keep those
/// entries synchronized.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn compile_instrument(
    definition: &InstrumentDefinition,
    context: &CompileContext,
) -> CompileResult {
    let mut diagnostics = definition.validate();
    if let Err(error) = context.process_spec.validate() {
        diagnostics.push(
            Diagnostic::error(DiagnosticCode::CompileError, error.to_string())
                .with_path("process_spec"),
        );
    }
    let required_input_channels = definition.required_input_channels();
    if context.process_spec.input_channels != required_input_channels {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                format!(
                    "process spec input channel count must be {required_input_channels} for this instrument"
                ),
            )
            .with_path("process_spec.input_channels"),
        );
    }
    if has_errors(&diagnostics) {
        return CompileResult {
            instrument: None,
            diagnostics,
        };
    }

    let parameter_catalog = ParameterCatalog::from_definition(definition);
    let mut asset_cache = HashMap::new();
    let mut ir_cache = HashMap::new();
    let mut wavetable_asset_cache = HashMap::new();
    let mut spectral_asset_cache = HashMap::new();
    let mut spectral_plan_cache = HashMap::new();

    let performance =
        compile_performance(&definition.performance, context.process_spec.sample_rate);
    let mut choke_groups = HashMap::new();
    let layers = definition
        .layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| layer.enabled)
        .map(|(definition_index, layer)| {
            let generator = generator::compile_generator(
                &layer.generator,
                definition_index,
                &layer.id,
                &parameter_catalog,
                &context.definition_base_dir,
                context.process_spec.sample_rate,
                context.process_spec.max_block_size,
                &mut asset_cache,
                &mut wavetable_asset_cache,
                &mut spectral_asset_cache,
                &mut spectral_plan_cache,
                &mut diagnostics,
            );
            let envelope_path = format!("layers[{definition_index}].envelope");
            let envelope = compile_adsr(
                layer.envelope,
                context.process_spec.sample_rate,
                &envelope_path,
                &mut diagnostics,
            );
            let parameters = CompiledLayerParameters {
                gain: parameter_catalog
                    .parameter_handle(&layer_parameter_id(&layer.id, "gain"))
                    .expect("layer gain catalog entry exists"),
                pan: parameter_catalog
                    .parameter_handle(&layer_parameter_id(&layer.id, "pan"))
                    .expect("layer pan catalog entry exists"),
                tuning: parameter_catalog
                    .parameter_handle(&layer_parameter_id(&layer.id, "tuning"))
                    .expect("layer tuning catalog entry exists"),
            };
            let processors = processor::compile_processor_chain(
                &layer.processors,
                processor::ProcessorPlacement::Layer,
                Some(&layer.id),
                &format!("layers[{definition_index}].processors"),
                &parameter_catalog,
                context.process_spec.sample_rate,
                &context.definition_base_dir,
                &mut ir_cache,
                &mut diagnostics,
            );
            let max_path_latency_frames = generator
                .max_intrinsic_latency_frames()
                .saturating_add(processor_chain_latency(&processors));
            CompiledLayer {
                definition_index,
                id: layer.id.clone(),
                trigger: compile_trigger(layer.trigger),
                choke_group: layer.choke_group.as_ref().map(|name| {
                    let next = choke_groups.len();
                    *choke_groups.entry(name.clone()).or_insert(next)
                }),
                parameters,
                envelope,
                generator,
                max_path_latency_frames,
                processors,
            }
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();

    let voice_processors = processor::compile_processor_chain(
        &definition.voice_processors,
        processor::ProcessorPlacement::Voice,
        None,
        "voice_processors",
        &parameter_catalog,
        context.process_spec.sample_rate,
        &context.definition_base_dir,
        &mut ir_cache,
        &mut diagnostics,
    );
    let mut global_processors = processor::compile_processor_chain(
        &definition.global_processors,
        processor::ProcessorPlacement::Global,
        None,
        "global_processors",
        &parameter_catalog,
        context.process_spec.sample_rate,
        &context.definition_base_dir,
        &mut ir_cache,
        &mut diagnostics,
    );

    let (sources, instrument_sources, routes, route_ranges) = modulation::compile_modulation(
        definition,
        &parameter_catalog,
        context.process_spec.sample_rate,
        &mut diagnostics,
    );
    let used_voice_sources = compile_used_voice_sources(&routes, sources.len());
    let vectors = compile_vectors(definition, &layers, &parameter_catalog, &mut diagnostics);
    if has_errors(&diagnostics) {
        return CompileResult {
            instrument: None,
            diagnostics,
        };
    }

    let layer_alignment_latency_frames = layers
        .iter()
        .map(|layer| layer.max_path_latency_frames)
        .max()
        .unwrap_or(0);
    let voice_processor_latency = processor_chain_latency(&voice_processors);
    assign_external_input_alignment(
        &mut global_processors,
        layer_alignment_latency_frames.saturating_add(voice_processor_latency),
    );
    let global_processor_latency = processor_chain_latency(&global_processors);
    let effective_parameter_maxima = effective_parameter_maxima(
        &parameter_catalog,
        &layers,
        &voice_processors,
        &global_processors,
    );

    let compiled = CompiledInstrument {
        process_sample_rate: context.process_spec.sample_rate,
        layer_alignment_latency_frames,
        reported_latency_frames: layer_alignment_latency_frames
            .saturating_add(voice_processor_latency)
            .saturating_add(global_processor_latency),
        external_audio: definition.external_audio.map(|external_audio| {
            CompiledExternalAudioInput {
                channels: external_audio.channels,
            }
        }),
        metadata: CompiledMetadata {
            name: definition.metadata.name.clone(),
            author: definition.metadata.author.clone(),
            description: definition.metadata.description.clone(),
        },
        performance,
        analog_drift: definition
            .analog_drift
            .filter(|drift| drift.pitch_cents != 0.0 || drift.filter_cents != 0.0)
            .map(compile_analog_drift),
        layers,
        voice_processors,
        global_processors,
        parameter_catalog,
        effective_parameter_maxima,
        sources,
        used_voice_sources,
        routes,
        route_ranges,
        instrument_sources,
        vectors,
        macro_definitions: definition.macros.clone().into_boxed_slice(),
        vector_definitions: definition.vectors.clone().into_boxed_slice(),
        diagnostics: diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
            .cloned()
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    };
    CompileResult {
        instrument: Some(Arc::new(compiled)),
        diagnostics,
    }
}

fn processor_chain_latency(processors: &[CompiledProcessor]) -> usize {
    processors.iter().fold(0, |total, processor| {
        total.saturating_add(processor.processor.intrinsic_latency_frames())
    })
}

fn compile_used_voice_sources(routes: &[CompiledRoute], source_count: usize) -> Box<[bool]> {
    let mut used = vec![false; source_count];
    for route in routes {
        if let CompiledSourceRef::Voice(handle) = route.source
            && let Some(value) = used.get_mut(handle.index())
        {
            *value = true;
        }
    }
    used.into_boxed_slice()
}

fn assign_external_input_alignment(
    processors: &mut [CompiledProcessor],
    mut preceding_latency_frames: usize,
) {
    for processor in processors {
        match &mut processor.processor {
            CompiledProcessorKind::Gate(value)
                if value.detector == CompiledDynamicsDetector::ExternalAudio =>
            {
                value.external_input_alignment_frames = preceding_latency_frames;
            }
            CompiledProcessorKind::Compressor(value)
                if value.detector == CompiledDynamicsDetector::ExternalAudio =>
            {
                value.external_input_alignment_frames = preceding_latency_frames;
            }
            CompiledProcessorKind::Vocoder(value) => {
                value.external_input_alignment_frames = preceding_latency_frames;
            }
            CompiledProcessorKind::EnvelopeTransfer(value) => {
                value.external_input_alignment_frames = preceding_latency_frames;
            }
            CompiledProcessorKind::SpectralMorph(value) => {
                value.external_input_alignment_frames = preceding_latency_frames;
            }
            _ => {}
        }
        preceding_latency_frames =
            preceding_latency_frames.saturating_add(processor.processor.intrinsic_latency_frames());
    }
}

fn compile_performance(
    performance: &sonalloy_schema::definition::PerformanceDefinition,
    sample_rate: f64,
) -> CompiledPerformance {
    match performance {
        sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony,
            voice_stealing,
            choke_groups,
            headroom,
        } => CompiledPerformance {
            mode: CompiledPerformanceMode::Polyphonic {
                voice_stealing: match voice_stealing {
                    VoiceStealingDefinition::QuietestReleasingThenOldest => {
                        CompiledVoiceStealing::QuietestReleasingThenOldest
                    }
                },
                choke_groups: CompiledChokeGroups::new(choke_groups),
            },
            voice_count: usize::from(*polyphony),
            polyphony_headroom_gain: match headroom {
                PolyphonyHeadroomMode::Auto => 1.0 / f32::from(*polyphony).sqrt(),
                PolyphonyHeadroomMode::None => 1.0,
                PolyphonyHeadroomMode::FixedDb { db } => db_to_linear(*db),
            },
        },
        sonalloy_schema::definition::PerformanceDefinition::Monophonic { legato, portamento } => {
            CompiledPerformance {
                mode: CompiledPerformanceMode::Monophonic {
                    legato: *legato,
                    portamento_frames: portamento.map(|value| {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        { (f64::from(value.time_seconds) * sample_rate).round() as usize }.max(1)
                    }),
                },
                voice_count: 1,
                polyphony_headroom_gain: 1.0,
            }
        }
    }
}

fn compile_analog_drift(definition: AnalogDriftDefinition) -> CompiledAnalogDrift {
    CompiledAnalogDrift {
        pitch_cents: definition.pitch_cents,
        filter_cents: definition.filter_cents,
        rate_hz: definition.rate_hz,
        seed: definition.seed,
    }
}

fn compile_vectors(
    definition: &InstrumentDefinition,
    layers: &[CompiledLayer],
    catalog: &ParameterCatalog,
    diagnostics: &mut Vec<Diagnostic>,
) -> Box<[CompiledVector]> {
    let mut result = Vec::with_capacity(definition.vectors.len());
    for (vector_index, vector) in definition.vectors.iter().enumerate() {
        let layer_index = |id: &str| {
            layers
                .iter()
                .position(|layer| layer.id == id)
                .ok_or_else(|| {
                    Box::new(
                        Diagnostic::error(
                            DiagnosticCode::ParameterNotFound,
                            "vector layer is not present in the compiled layer table",
                        )
                        .with_path(format!("vectors[{vector_index}]")),
                    )
                })
        };
        let parameter = |axis: &str| {
            catalog
                .parameter_handle(&format!("vector.{}.{}", vector_id(vector), axis))
                .ok_or_else(|| {
                    Box::new(
                        Diagnostic::error(
                            DiagnosticCode::ParameterNotFound,
                            "vector axis is not present in the parameter catalog",
                        )
                        .with_path(format!("vectors[{vector_index}]")),
                    )
                })
        };
        let compiled = match vector {
            VectorDefinition::TwoWay {
                layer_a, layer_b, ..
            } => layer_index(layer_a)
                .and_then(|a| layer_index(layer_b).map(|b| (a, b)))
                .and_then(|(a, b)| {
                    parameter("position").map(|position| CompiledVector::TwoWay {
                        position,
                        layers: [a, b],
                    })
                }),
            VectorDefinition::FourWay {
                top_left,
                top_right,
                bottom_left,
                bottom_right,
                ..
            } => layer_index(top_left)
                .and_then(|top_left| layer_index(top_right).map(|top_right| (top_left, top_right)))
                .and_then(|(top_left, top_right)| {
                    layer_index(bottom_left).map(|bottom_left| (top_left, top_right, bottom_left))
                })
                .and_then(|(top_left, top_right, bottom_left)| {
                    layer_index(bottom_right)
                        .map(|bottom_right| (top_left, top_right, bottom_left, bottom_right))
                })
                .and_then(|(top_left, top_right, bottom_left, bottom_right)| {
                    parameter("x").and_then(|x| {
                        parameter("y").map(|y| CompiledVector::FourWay {
                            x,
                            y,
                            layers: [top_left, top_right, bottom_left, bottom_right],
                        })
                    })
                }),
        };
        match compiled {
            Ok(value) => result.push(value),
            Err(error) => diagnostics.push(*error),
        }
    }
    result.into_boxed_slice()
}

fn vector_id(vector: &VectorDefinition) -> &str {
    match vector {
        VectorDefinition::TwoWay { id, .. } | VectorDefinition::FourWay { id, .. } => id,
    }
}

fn effective_parameter_maxima(
    parameter_catalog: &ParameterCatalog,
    layers: &[CompiledLayer],
    voice_processors: &[CompiledProcessor],
    global_processors: &[CompiledProcessor],
) -> Box<[f32]> {
    let mut maxima = parameter_catalog
        .parameters()
        .iter()
        .map(|parameter| parameter.max)
        .collect::<Vec<_>>();
    for processor in layers
        .iter()
        .flat_map(|layer| layer.processors.iter())
        .chain(voice_processors.iter())
        .chain(global_processors.iter())
    {
        match &processor.processor {
            CompiledProcessorKind::Filter(filter) => {
                if let Some(maximum) = maxima.get_mut(filter.parameters.cutoff.index()) {
                    *maximum = maximum.min(filter.effective_max_cutoff_hz);
                }
            }
            CompiledProcessorKind::LadderFilter(filter) => {
                if let Some(maximum) = maxima.get_mut(filter.parameters.cutoff.index()) {
                    *maximum = maximum.min(filter.effective_max_cutoff_hz);
                }
            }
            _ => {}
        }
    }
    maxima.into_boxed_slice()
}

#[allow(clippy::too_many_lines)]
fn brown_noise_coefficient(sample_rate: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let coefficient = (-std::f64::consts::TAU * 20.0 / sample_rate).exp() as f32;
    coefficient.clamp(0.0, 1.0)
}

#[allow(clippy::cast_possible_truncation)]
fn brown_noise_gain(brown_coefficient: f32) -> f32 {
    let coefficient = f64::from(brown_coefficient);
    ((1.0 + coefficient) / (1.0 - coefficient)).sqrt() as f32
}

fn asset_diagnostic(error: &AssetError) -> (DiagnosticCode, &'static str) {
    match error {
        AssetError::NotFound(_) => (DiagnosticCode::AssetNotFound, "asset is unavailable"),
        AssetError::HashMismatch { .. } => (
            DiagnosticCode::AssetHashMismatch,
            "asset sha256 does not match",
        ),
        AssetError::Decode(_) => (
            DiagnosticCode::AssetDecodeFailed,
            "asset could not be decoded",
        ),
        AssetError::Resample(_) => (
            DiagnosticCode::AssetDecodeFailed,
            "asset could not be prepared",
        ),
    }
}

fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
}

fn compile_trigger(
    trigger: sonalloy_schema::definition::LayerTriggerDefinition,
) -> CompiledLayerTrigger {
    CompiledLayerTrigger {
        event: trigger.event,
        key_min: trigger.key_min,
        key_max: trigger.key_max,
        velocity_min: trigger.velocity_min,
        velocity_max: trigger.velocity_max,
    }
}

fn compile_adsr(
    definition: AdsrDefinition,
    sample_rate: f64,
    base_path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledAdsr {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let floor_samples = (sample_rate * f64::from(DEFAULT_DECLICK_FLOOR_SECONDS))
        .round()
        .max(1.0) as usize;
    let attack_samples = seconds_to_samples(
        definition.attack_seconds,
        sample_rate,
        base_path,
        "attack_seconds",
        diagnostics,
    );
    let release_samples = seconds_to_samples(
        definition.release_seconds,
        sample_rate,
        base_path,
        "release_seconds",
        diagnostics,
    );
    let curve_k = definition.decay_depth_db * std::f32::consts::LN_10 / 20.0;
    CompiledAdsr {
        attack_samples: if definition.declick {
            attack_samples.max(floor_samples)
        } else {
            attack_samples
        },
        decay_samples: seconds_to_samples(
            definition.decay_seconds,
            sample_rate,
            base_path,
            "decay_seconds",
            diagnostics,
        ),
        sustain_level: definition.sustain_level,
        release_samples: if definition.declick {
            release_samples.max(floor_samples)
        } else {
            release_samples
        },
        attack_curve: definition.attack_curve,
        decay_curve: definition.decay_curve,
        release_curve: definition.release_curve,
        curve_k,
        curve_norm_inv: 1.0 / (1.0 - (-curve_k).exp()),
    }
}

fn seconds_to_samples(
    seconds: f32,
    sample_rate: f64,
    base_path: &str,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> usize {
    let frames = (f64::from(seconds) * sample_rate).round();
    #[allow(clippy::cast_precision_loss)]
    let max_usize = usize::MAX as f64;
    if !frames.is_finite() || frames < 0.0 || frames > max_usize {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::CompileError,
                "envelope duration does not fit in the process frame counter",
            )
            .with_path(format!("{base_path}.{field}")),
        );
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        frames as usize
    }
}

fn effective_max_cutoff(sample_rate: f64) -> f32 {
    #[allow(clippy::manual_clamp)]
    let max = (sample_rate * 0.45).min(20_000.0).max(1.0);
    #[allow(clippy::cast_possible_truncation)]
    {
        max as f32
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::{CompileContext, compile_instrument};
    use sonalloy_runtime::ir::{CompiledOscillatorBackend, CompiledProcessorKind};
    use sonalloy_runtime::process::ProcessSpec;
    pub(crate) fn definition() -> InstrumentDefinition {
        InstrumentDefinition {
            schema_version: CURRENT_SCHEMA_VERSION,
            external_audio: None,
            metadata: InstrumentMetadata {
                name: "Test".to_owned(),
                author: None,
                description: None,
                category: None,
                tags: Vec::new(),
                recommended_range: None,
            },
            performance: PerformanceDefinition::Polyphonic {
                polyphony: 4,
                voice_stealing: VoiceStealingDefinition::QuietestReleasingThenOldest,
                choke_groups: Vec::new(),
                headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
            },
            layers: vec![LayerDefinition {
                id: "body".to_owned(),
                enabled: true,
                trigger: LayerTriggerDefinition {
                    event: LayerTriggerEvent::NoteOn,
                    key_min: 0,
                    key_max: 127,
                    velocity_min: 1,
                    velocity_max: 127,
                },
                gain_db: -12.0,
                choke_group: None,
                pan: 0.0,
                tuning_cents: 0.0,
                envelope: AdsrDefinition {
                    attack_seconds: 0.01,
                    decay_seconds: 0.2,
                    sustain_level: 0.7,
                    release_seconds: 0.3,
                    attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
                    decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                    release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                    decay_depth_db: 60.0,
                    declick: true,
                },
                generator: GeneratorDefinition::Oscillator(OscillatorDefinition {
                    waveform: OscillatorWaveform::Sine,
                    phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                    phase: 0.0,
                    hard_sync: None,
                    waveshaping: None,
                    phase_distortion: None,
                    wavefold: None,
                    feedback: None,
                    unison: None,
                    nonlinear_scope: sonalloy_schema::definition::NonlinearScopeDefinition::default(
                    ),
                }),
                processors: Vec::new(),
            }],
            voice_processors: Vec::new(),
            global_processors: Vec::new(),
            modulation: None,
            macros: Vec::new(),
            vectors: Vec::new(),
            analog_drift: None,
        }
    }
    use sonalloy_schema::definition::{
        AdsrDefinition, CURRENT_SCHEMA_VERSION, GeneratorDefinition, InstrumentDefinition,
        InstrumentMetadata, LayerDefinition, LayerTriggerDefinition, LayerTriggerEvent,
        ModulationCurve, OscillatorDefinition, OscillatorWaveform, PerformanceDefinition,
        ProcessorDefinition, VoiceStealingDefinition,
    };
    use sonalloy_schema::diagnostics::{DiagnosticCode, DiagnosticSeverity};
    use sonalloy_schema::parameter::ParameterHandle;

    fn compiled_layer_envelope(
        definition: &sonalloy_schema::definition::InstrumentDefinition,
        sample_rate: f64,
    ) -> sonalloy_runtime::ir::CompiledAdsr {
        let result = compile_instrument(
            definition,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: sonalloy_runtime::process::ProcessSpec::new(sample_rate, 64, 0, 2)
                    .expect("valid spec"),
            },
        );
        result.instrument.expect("definition compiles").layers[0].envelope
    }

    #[test]
    fn adsr_declick_floor_prevents_step_and_allows_explicit_bypass() {
        let mut definition = definition();
        definition.layers[0].envelope.attack_seconds = 0.0;
        definition.layers[0].envelope.release_seconds = 0.0;

        definition.layers[0].envelope.declick = true;
        let declicked = compiled_layer_envelope(&definition, 48_000.0);
        assert_eq!(declicked.attack_samples, 24);
        assert_eq!(declicked.release_samples, 24);

        definition.layers[0].envelope.declick = false;
        let direct = compiled_layer_envelope(&definition, 48_000.0);
        assert_eq!(direct.attack_samples, 0);
        assert_eq!(direct.release_samples, 0);
    }

    pub(crate) fn context() -> CompileContext {
        CompileContext {
            definition_base_dir: PathBuf::from("."),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
        }
    }

    #[test]
    fn oscillator_backend_frequency_limits_are_rate_derived() {
        assert!(
            (CompiledOscillatorBackend::Basic.effective_max_frequency(48_000.0) - 21_600.0).abs()
                < f32::EPSILON
        );
        assert!(
            (CompiledOscillatorBackend::VariableShapeSync {
                sync_ratio: ParameterHandle::new(0),
            }
            .effective_max_frequency(48_000.0)
                - 11_520.0)
                .abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn valid_definition_compiles_to_catalog_bindings() {
        let source = definition();
        let result = compile_instrument(&source, &context());
        let compiled = result.instrument.expect("compiled instrument");
        assert_eq!(result.diagnostics, Vec::new());
        assert_eq!(compiled.layers.len(), 1);
        assert_eq!(compiled.parameters()[0].id, "layer.body.gain");
        assert_eq!(
            compiled.parameter_handle("layer.body.gain"),
            Some(compiled.layers[0].parameters.gain)
        );
    }

    #[test]
    fn cutoff_is_clamped_with_a_warning_but_catalog_range_is_stable() {
        let mut source = definition();
        source.voice_processors.push(ProcessorDefinition::Filter(
            sonalloy_schema::definition::FilterProcessorDefinition {
                id: "tone".to_owned(),
                mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
                cutoff_hz: 20_000.0,
                resonance: 0.1,
            },
        ));
        let low_rate = CompileContext {
            process_spec: ProcessSpec::new(22_050.0, 257, 0, 2).expect("valid spec"),
            ..context()
        };
        let result = compile_instrument(&source, &low_rate);
        let compiled = result.instrument.expect("compiled");
        let warning = result.diagnostics.iter().find(|diagnostic| {
            diagnostic.severity == DiagnosticSeverity::Warning
                && diagnostic.code == DiagnosticCode::FilterCutoffClamped
        });
        assert_eq!(
            warning.expect("cutoff warning").message,
            "cutoff exceeds the process-safe maximum and will be clamped to 9922.500 Hz during DSP processing"
        );
        assert!(
            (match &compiled.voice_processors[0].processor {
                CompiledProcessorKind::Filter(filter) => filter.effective_max_cutoff_hz,
                _ => panic!("voice processor must be a filter"),
            } - 9_922.5)
                .abs()
                < 0.1
        );
        assert!(
            (compiled
                .parameters()
                .iter()
                .find(|parameter| parameter.id == "voice.processor.tone.cutoff")
                .expect("cutoff parameter")
                .default
                - 20_000.0)
                .abs()
                < 0.1
        );
        assert!((compiled.parameters().last().expect("resonance").max - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn ladder_cutoff_is_clamped_with_a_warning() {
        let mut source = definition();
        source
            .voice_processors
            .push(ProcessorDefinition::LadderFilter(
                sonalloy_schema::definition::LadderFilterProcessorDefinition {
                    id: "ladder".to_owned(),
                    cutoff_hz: 20_000.0,
                    resonance: 0.1,
                    drive: 0.0,
                    passband_compensation: 0.0,
                    oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(
                    ),
                },
            ));
        let low_rate = CompileContext {
            process_spec: ProcessSpec::new(22_050.0, 257, 0, 2).expect("valid spec"),
            ..context()
        };
        let result = compile_instrument(&source, &low_rate);
        let compiled = result.instrument.expect("compiled");
        let warnings = result
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.severity == DiagnosticSeverity::Warning
                    && diagnostic.code == DiagnosticCode::FilterCutoffClamped
            })
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0].message,
            "cutoff exceeds the process-safe maximum and will be clamped to 9922.500 Hz during DSP processing"
        );
        assert_eq!(
            warnings[0].path.as_deref(),
            Some("voice_processors[0].cutoff_hz")
        );
        assert!(
            (match &compiled.voice_processors[0].processor {
                CompiledProcessorKind::LadderFilter(filter) => filter.effective_max_cutoff_hz,
                _ => panic!("voice processor must be a ladder filter"),
            } - 9_922.5)
                .abs()
                < 0.1
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn invalid_definition_does_not_produce_compiled_state() {
        let mut source = definition();
        source.layers[0].gain_db = 99.0;
        let result = compile_instrument(&source, &context());
        assert!(result.instrument.is_none());
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn all_voice_source_kinds_compile_with_routes() {
        let mut source = definition();
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![
                sonalloy_schema::definition::ModulationSourceDefinition::Lfo(
                    sonalloy_schema::definition::LfoDefinition {
                        id: "slow_lfo".to_owned(),
                        waveform: sonalloy_schema::definition::LfoWaveform::Sine,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 2.0,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        phase: 0.0,
                        phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::Envelope(
                    sonalloy_schema::definition::ModEnvelopeDefinition {
                        id: "mod_env".to_owned(),
                        attack_seconds: 0.01,
                        decay_seconds: 0.1,
                        sustain_level: 0.5,
                        release_seconds: 0.1,
                        attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
                        decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                        release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                        decay_depth_db: 60.0,
                        declick: true,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::Random(
                    sonalloy_schema::definition::RandomDefinition {
                        id: "random".to_owned(),
                        seed: 7,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::Mseg(
                    sonalloy_schema::definition::MsegDefinition {
                        id: "motion_env".to_owned(),
                        initial_value: 0.0,
                        segments: vec![sonalloy_schema::definition::MsegSegmentDefinition {
                            duration: sonalloy_schema::definition::ModulationDurationDefinition {
                                value: 0.1,
                                unit: sonalloy_schema::definition::ModulationDurationUnit::Seconds,
                            },
                            target: 1.0,
                            curve: sonalloy_schema::definition::ModulationSegmentCurve::Linear,
                        }],
                        loop_range: None,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::Step(
                    sonalloy_schema::definition::StepModulatorDefinition {
                        id: "step".to_owned(),
                        values: vec![-1.0, 1.0],
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 2.0,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        slew_seconds: 0.0,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::SampleHold(
                    sonalloy_schema::definition::SampleHoldDefinition {
                        id: "sample_hold".to_owned(),
                        seed: 11,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 2.0,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        slew_seconds: 0.0,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::SmoothRandom(
                    sonalloy_schema::definition::SmoothRandomDefinition {
                        id: "smooth_random".to_owned(),
                        seed: 13,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 2.0,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                    },
                ),
            ],
            routes: vec![
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "slow_lfo".to_owned(),
                    target: "layer.body.gain".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 7.2,
                        unit: sonalloy_schema::parameter::ModulationUnit::Decibels,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "mod_env".to_owned(),
                    target: "layer.body.pan".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 0.4,
                        unit: sonalloy_schema::parameter::ModulationUnit::Pan,
                    },
                    curve: ModulationCurve::SmoothStep,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "random".to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 120.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "motion_env".to_owned(),
                    target: "layer.body.pan".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 0.4,
                        unit: sonalloy_schema::parameter::ModulationUnit::Pan,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "step".to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 120.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "sample_hold".to_owned(),
                    target: "layer.body.gain".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 7.2,
                        unit: sonalloy_schema::parameter::ModulationUnit::Decibels,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "smooth_random".to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 120.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
            ],
        });
        let result = compile_instrument(&source, &context());
        let compiled = result.instrument.expect("all source kinds compile");
        assert_eq!(compiled.sources.len(), 9);
        assert_eq!(compiled.routes.len(), 7);
        assert!(
            compiled
                .routes
                .iter()
                .all(|route| route.target.index() < compiled.parameters().len())
        );
    }
}
