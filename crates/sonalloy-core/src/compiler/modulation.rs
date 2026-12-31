use std::collections::{HashMap, HashSet};

use sonalloy_runtime::dsp::db_to_linear;
use sonalloy_runtime::ir::{
    CompiledEnvelopeFollower, CompiledInstrumentSource, CompiledInstrumentSourceKind, CompiledLfo,
    CompiledModEnvelope, CompiledMseg, CompiledMsegSegment, CompiledRandom, CompiledRoute,
    CompiledSampleHold, CompiledSmoothRandom, CompiledSource, CompiledSourceRef, CompiledStep,
    CompiledVoiceSource, InstrumentSourceHandle, RouteRange, SourceHandle,
};
use sonalloy_schema::definition::{
    AdsrDefinition, InstrumentDefinition, LfoDefinition, ModulationSourceDefinition, MsegDefinition,
};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};
use sonalloy_schema::parameter::{BUILTIN_SOURCE_IDS, ParameterCatalog, ParameterOwner};

use super::{compile_adsr, source_id_hash};

type CompiledModulation = (
    Box<[CompiledSource]>,
    Box<[CompiledInstrumentSource]>,
    Box<[CompiledRoute]>,
    Box<[RouteRange]>,
);

#[allow(clippy::too_many_lines)]
pub(super) fn compile_modulation(
    definition: &InstrumentDefinition,
    catalog: &ParameterCatalog,
    sample_rate: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> CompiledModulation {
    let mut sources = Vec::with_capacity(BUILTIN_SOURCE_IDS.len());
    sources.push(CompiledSource {
        id: "velocity".to_owned(),
        source: CompiledVoiceSource::Velocity,
    });
    sources.push(CompiledSource {
        id: "key_tracking".to_owned(),
        source: CompiledVoiceSource::KeyTracking,
    });
    let mut source_lookup = HashMap::new();
    for (index, source) in sources.iter().enumerate() {
        source_lookup.insert(
            source.id.clone(),
            CompiledSourceRef::Voice(SourceHandle::new(index)),
        );
    }
    if let Some(modulation) = &definition.modulation {
        for (source_index, source) in modulation.sources.iter().enumerate() {
            if matches!(source, ModulationSourceDefinition::EnvelopeFollower(_)) {
                continue;
            }
            let compiled = match source {
                ModulationSourceDefinition::Lfo(value) => {
                    CompiledVoiceSource::Lfo(compile_lfo(value))
                }
                ModulationSourceDefinition::Envelope(value) => {
                    let envelope_path = format!("modulation.sources[{source_index}]");
                    CompiledVoiceSource::Envelope(CompiledModEnvelope {
                        envelope: compile_adsr(
                            AdsrDefinition {
                                attack_seconds: value.attack_seconds,
                                decay_seconds: value.decay_seconds,
                                sustain_level: value.sustain_level,
                                release_seconds: value.release_seconds,
                                attack_curve: value.attack_curve,
                                decay_curve: value.decay_curve,
                                release_curve: value.release_curve,
                                decay_depth_db: value.decay_depth_db,
                                declick: value.declick,
                            },
                            sample_rate,
                            &envelope_path,
                            diagnostics,
                        ),
                    })
                }
                ModulationSourceDefinition::Random(value) => {
                    CompiledVoiceSource::Random(CompiledRandom {
                        seed: value.seed,
                        source_hash: source_id_hash(&value.id),
                    })
                }
                ModulationSourceDefinition::Mseg(value) => {
                    CompiledVoiceSource::Mseg(compile_mseg(value))
                }
                ModulationSourceDefinition::Step(value) => {
                    CompiledVoiceSource::Step(CompiledStep {
                        values: value.values.clone().into_boxed_slice(),
                        rate: value.rate.value,
                        rate_unit: value.rate.unit,
                        slew_seconds: value.slew_seconds,
                    })
                }
                ModulationSourceDefinition::SampleHold(value) => {
                    CompiledVoiceSource::SampleHold(CompiledSampleHold {
                        seed: value.seed,
                        source_hash: source_id_hash(&value.id),
                        rate: value.rate.value,
                        rate_unit: value.rate.unit,
                        slew_seconds: value.slew_seconds,
                    })
                }
                ModulationSourceDefinition::SmoothRandom(value) => {
                    CompiledVoiceSource::SmoothRandom(CompiledSmoothRandom {
                        seed: value.seed,
                        source_hash: source_id_hash(&value.id),
                        rate: value.rate.value,
                        rate_unit: value.rate.unit,
                    })
                }
                ModulationSourceDefinition::EnvelopeFollower(_) => continue,
            };
            let handle = SourceHandle::new(sources.len());
            source_lookup.insert(
                source_id(source).to_owned(),
                CompiledSourceRef::Voice(handle),
            );
            sources.push(CompiledSource {
                id: source_id(source).to_owned(),
                source: compiled,
            });
        }
    }

    let required_source_ids = definition
        .modulation
        .as_ref()
        .map(|modulation| {
            modulation
                .routes
                .iter()
                .flat_map(|route| {
                    [
                        Some(route.source.as_str()),
                        route.depth_control.map(|_| "mod_wheel"),
                    ]
                    .into_iter()
                    .flatten()
                })
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let mut instrument_sources = Vec::new();
    for (id, source) in [
        ("pitch_bend", CompiledInstrumentSourceKind::PitchBend),
        ("mod_wheel", CompiledInstrumentSourceKind::ModWheel),
        ("aftertouch", CompiledInstrumentSourceKind::Aftertouch),
        (
            "transport_beat_phase",
            CompiledInstrumentSourceKind::BeatPhase,
        ),
        (
            "transport_bar_phase",
            CompiledInstrumentSourceKind::BarPhase,
        ),
    ] {
        if !required_source_ids.contains(id) {
            continue;
        }
        insert_instrument_source(id, source, &mut instrument_sources, &mut source_lookup);
    }
    for macro_definition in &definition.macros {
        let id = format!("macro.{}", macro_definition.id);
        if !required_source_ids.contains(id.as_str()) {
            continue;
        }
        let parameter = catalog
            .parameter_handle(&id)
            .expect("macro parameter catalog entry exists");
        insert_instrument_source(
            &id,
            CompiledInstrumentSourceKind::Macro { parameter },
            &mut instrument_sources,
            &mut source_lookup,
        );
    }
    if let Some(modulation) = &definition.modulation {
        for source in &modulation.sources {
            let ModulationSourceDefinition::EnvelopeFollower(value) = source else {
                continue;
            };
            if !required_source_ids.contains(value.id.as_str()) {
                continue;
            }
            insert_instrument_source(
                &value.id,
                CompiledInstrumentSourceKind::EnvelopeFollower(CompiledEnvelopeFollower {
                    attack_coeff: super::processor::time_constant_coefficient(
                        value.attack_ms / 1_000.0,
                        sample_rate,
                    ),
                    release_coeff: super::processor::time_constant_coefficient(
                        value.release_ms / 1_000.0,
                        sample_rate,
                    ),
                    input_gain_linear: db_to_linear(value.input_gain_db),
                }),
                &mut instrument_sources,
                &mut source_lookup,
            );
        }
    }
    let mut unresolved_routes = Vec::new();
    if let Some(modulation) = &definition.modulation {
        for (index, route) in modulation.routes.iter().enumerate() {
            let Some(target) = catalog.parameter_handle(&route.target) else {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ParameterNotFound,
                        "route target does not name a continuous parameter",
                    )
                    .with_path(format!("modulation.routes[{index}].target")),
                );
                continue;
            };
            let source = source_lookup.get(&route.source).copied();
            let Some(source) = source else {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::SourceNotFound,
                        "route source is not defined",
                    )
                    .with_path(format!("modulation.routes[{index}].source")),
                );
                continue;
            };
            let descriptor = catalog
                .descriptor(target)
                .expect("compiled route target handle must be valid");
            if route.depth.unit != descriptor.modulation_unit() {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::RouteDepthUnitInvalid,
                        "route depth unit does not match the target parameter",
                    )
                    .with_path(format!("modulation.routes[{index}].depth.unit"))
                    .with_detail(format!(
                        "expected {:?}, received {:?}",
                        descriptor.modulation_unit(),
                        route.depth.unit
                    )),
                );
                continue;
            }
            let maximum = descriptor.max_modulation_depth();
            if !route.depth.value.is_finite() || route.depth.value.abs() > maximum {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::RouteDepthInvalid,
                        "route depth exceeds the target modulation range",
                    )
                    .with_path(format!("modulation.routes[{index}].depth.value"))
                    .with_detail(format!(
                        "allowed absolute depth is at most {maximum} {:?}",
                        descriptor.modulation_unit()
                    )),
                );
                continue;
            }
            if !route_source_allowed(descriptor.owner, source) {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::GlobalRouteScopeInvalid,
                        "global processor targets accept only shared external controls",
                    )
                    .with_path(format!("modulation.routes[{index}].source")),
                );
                continue;
            }
            unresolved_routes.push((
                target.index(),
                CompiledRoute {
                    source,
                    target,
                    depth: route.depth.value,
                    curve: route.curve,
                    depth_control: route
                        .depth_control
                        .map(|_| match source_lookup["mod_wheel"] {
                            CompiledSourceRef::Instrument(handle) => handle,
                            CompiledSourceRef::Voice(_) => {
                                unreachable!("mod wheel is instrument scoped")
                            }
                        }),
                },
            ));
        }
    }
    unresolved_routes.sort_by_key(|(target, _)| *target);
    let mut routes = Vec::with_capacity(unresolved_routes.len());
    let mut route_ranges = vec![RouteRange { start: 0, len: 0 }; catalog.parameters().len()];
    let mut index = 0;
    while index < unresolved_routes.len() {
        let target = unresolved_routes[index].0;
        let start = routes.len();
        while index < unresolved_routes.len() && unresolved_routes[index].0 == target {
            routes.push(unresolved_routes[index].1);
            index += 1;
        }
        route_ranges[target] = RouteRange {
            start,
            len: routes.len() - start,
        };
    }
    (
        sources.into_boxed_slice(),
        instrument_sources.into_boxed_slice(),
        routes.into_boxed_slice(),
        route_ranges.into_boxed_slice(),
    )
}

fn route_source_allowed(owner: ParameterOwner, source: CompiledSourceRef) -> bool {
    match owner {
        ParameterOwner::GlobalProcessor { .. } => {
            matches!(source, CompiledSourceRef::Instrument(_))
        }
        ParameterOwner::Macro { .. } => false,
        ParameterOwner::Layer { .. }
        | ParameterOwner::LayerGenerator { .. }
        | ParameterOwner::LayerProcessor { .. }
        | ParameterOwner::VoiceProcessor { .. }
        | ParameterOwner::VectorAxis { .. } => true,
    }
}

fn source_id(source: &ModulationSourceDefinition) -> &str {
    match source {
        ModulationSourceDefinition::Lfo(value) => &value.id,
        ModulationSourceDefinition::Envelope(value) => &value.id,
        ModulationSourceDefinition::Random(value) => &value.id,
        ModulationSourceDefinition::Mseg(value) => &value.id,
        ModulationSourceDefinition::Step(value) => &value.id,
        ModulationSourceDefinition::SampleHold(value) => &value.id,
        ModulationSourceDefinition::SmoothRandom(value) => &value.id,
        ModulationSourceDefinition::EnvelopeFollower(value) => &value.id,
    }
}

fn compile_lfo(value: &LfoDefinition) -> CompiledLfo {
    CompiledLfo {
        waveform: value.waveform,
        rate: value.rate.value,
        rate_unit: value.rate.unit,
        phase: value.phase,
        phase_mode: value.phase_mode,
        source_hash: source_id_hash(&value.id),
    }
}

fn compile_mseg(value: &MsegDefinition) -> CompiledMseg {
    CompiledMseg {
        initial_value: value.initial_value,
        segments: value
            .segments
            .iter()
            .map(|segment| CompiledMsegSegment {
                duration: segment.duration.value,
                duration_unit: segment.duration.unit,
                target: segment.target,
                curve: segment.curve,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        loop_range: value
            .loop_range
            .map(|loop_range| (loop_range.start_segment, loop_range.end_segment)),
    }
}

fn insert_instrument_source(
    id: &str,
    source: CompiledInstrumentSourceKind,
    sources: &mut Vec<CompiledInstrumentSource>,
    lookup: &mut HashMap<String, CompiledSourceRef>,
) {
    let handle = InstrumentSourceHandle::new(sources.len());
    let previous = lookup.insert(id.to_owned(), CompiledSourceRef::Instrument(handle));
    debug_assert!(previous.is_none(), "source identifier was already compiled");
    sources.push(CompiledInstrumentSource {
        id: id.to_owned(),
        source,
    });
}

#[cfg(test)]
mod tests {
    use super::super::tests::{context, definition};
    use crate::compiler::compile_instrument;
    use sonalloy_runtime::ir::CompiledInstrumentSourceKind;
    use sonalloy_schema::definition::ModulationCurve;
    use sonalloy_schema::definition::{
        ModulationDefinition, ModulationDepthDefinition, ModulationRouteDefinition,
    };
    use sonalloy_schema::diagnostics::DiagnosticCode;
    use sonalloy_schema::parameter::ModulationUnit;

    fn routes(depths: &[(ModulationUnit, f32)]) -> Vec<ModulationRouteDefinition> {
        depths
            .iter()
            .map(|(unit, value)| ModulationRouteDefinition {
                source: "velocity".to_owned(),
                target: "layer.body.gain".to_owned(),
                depth: ModulationDepthDefinition {
                    value: *value,
                    unit: *unit,
                },
                curve: ModulationCurve::Linear,
                depth_control: None,
            })
            .collect()
    }

    #[test]
    fn routes_resolve_to_dense_targets_and_validate_the_depth_contract() {
        let mut source = definition();
        source.modulation = Some(ModulationDefinition {
            sources: Vec::new(),
            routes: routes(&[
                (ModulationUnit::Decibels, 7.2),
                (ModulationUnit::Decibels, -14.4),
            ]),
        });
        let compiled = compile_instrument(&source, &context())
            .instrument
            .expect("routes compile");
        let compiled_routes = compiled.routes_for(compiled.layers[0].parameters.gain);
        assert_eq!(compiled_routes.len(), 2);
        assert!((compiled_routes[0].depth - 7.2).abs() < f32::EPSILON);
        assert!((compiled_routes[1].depth + 14.4).abs() < f32::EPSILON);

        let mut invalid_unit = definition();
        invalid_unit.modulation = Some(ModulationDefinition {
            sources: Vec::new(),
            routes: routes(&[(ModulationUnit::Pan, 1.0)]),
        });
        let mut excessive_depth = definition();
        excessive_depth.modulation = Some(ModulationDefinition {
            sources: Vec::new(),
            routes: routes(&[(ModulationUnit::Decibels, 72.1)]),
        });
        for (source, expected) in [
            (invalid_unit, DiagnosticCode::RouteDepthUnitInvalid),
            (excessive_depth, DiagnosticCode::RouteDepthInvalid),
        ] {
            let result = compile_instrument(&source, &context());
            assert!(result.instrument.is_none());
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code == expected),
                "{expected:?} must be reported: {:?}",
                result.diagnostics
            );
        }
    }

    #[test]
    fn macros_vectors_and_transport_sources_compile_as_instrument_bindings() {
        let mut source = definition();
        let mut bright = source.layers[0].clone();
        bright.id = "bright".to_owned();
        source.layers.push(bright);
        source
            .macros
            .push(sonalloy_schema::definition::MacroDefinition {
                id: "motion".to_owned(),
                name: "Motion".to_owned(),
                default: 0.25,
            });
        source
            .vectors
            .push(sonalloy_schema::definition::VectorDefinition::TwoWay {
                id: "tone".to_owned(),
                name: "Tone".to_owned(),
                layer_a: "body".to_owned(),
                layer_b: "bright".to_owned(),
                position: 0.25,
            });
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: Vec::new(),
            routes: vec![
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "macro.motion".to_owned(),
                    target: "vector.tone.position".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 1.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "transport_beat_phase".to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 20.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: ModulationCurve::Linear,
                    depth_control: None,
                },
            ],
        });

        let result = compile_instrument(&source, &context());
        let compiled = result.instrument.expect("instrument bindings compile");

        assert_eq!(compiled.macro_definitions.len(), 1);
        assert_eq!(compiled.vector_definitions.len(), 1);
        assert_eq!(compiled.vectors.len(), 1);
        assert!(compiled.parameter_handle("macro.motion").is_some());
        assert!(compiled.parameter_handle("vector.tone.position").is_some());
        assert!(
            compiled
                .instrument_sources
                .iter()
                .any(|source| matches!(&source.source, CompiledInstrumentSourceKind::Macro { .. }))
        );
        assert!(
            compiled
                .instrument_sources
                .iter()
                .any(|source| matches!(&source.source, CompiledInstrumentSourceKind::BeatPhase))
        );
        assert_eq!(compiled.routes.len(), 2);
    }

    #[test]
    fn macro_parameters_cannot_be_modulation_targets() {
        let mut source = definition();
        source
            .macros
            .push(sonalloy_schema::definition::MacroDefinition {
                id: "motion".to_owned(),
                name: "Motion".to_owned(),
                default: 0.0,
            });
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: Vec::new(),
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "velocity".to_owned(),
                target: "macro.motion".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 1.0,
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

    #[test]
    fn unresolved_routes_are_reported_without_panicking() {
        let mut source = definition();
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![],
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "missing".to_owned(),
                target: "layer.missing.gain".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 0.1,
                    unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                },
                curve: ModulationCurve::Linear,
                depth_control: None,
            }],
        });
        let result = compile_instrument(&source, &context());
        assert!(result.instrument.is_none());
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == DiagnosticCode::ParameterNotFound)
        );
    }
}
