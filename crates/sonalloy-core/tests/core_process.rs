use std::path::PathBuf;
use std::sync::Arc;

use approx::assert_relative_eq;
use sonalloy_core::{
    CompileContext, RenderError, RenderRequest, compile_instrument, render_instrument,
};
use sonalloy_runtime::InstrumentRuntime;
use sonalloy_runtime::process::{
    InstrumentProcessor, ProcessBlock, ProcessContext, ProcessEvent, ProcessEventKind, ProcessSpec,
    ScheduledEvent,
};
use sonalloy_runtime::trace::MAX_TRACE_OBSERVATIONS;
use sonalloy_schema::definition::{
    AdsrDefinition, AssetReference, DriveProcessorDefinition, GeneratorDefinition,
    InstrumentDefinition, LfoDefinition, LfoWaveform, MacroDefinition, ModulationCurve,
    ModulationDefinition, ModulationDepthDefinition, ModulationRouteDefinition,
    ModulationSourceDefinition, NoiseColor, NoiseDefinition, OscillatorDefinition,
    OscillatorWaveform, PerformanceDefinition, PortamentoDefinition, ProcessorDefinition,
    RandomDefinition, SampleZoneDefinition, SampleZonePlaybackDefinition,
};
use sonalloy_schema::diagnostics::DiagnosticCode;

#[path = "common/trace.rs"]
mod trace;
use trace::render_breakdown;

fn definition() -> InstrumentDefinition {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/basic-poly-synth.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("reference Definition exists"))
        .expect("reference Definition parses")
}

fn process_runtime(
    runtime: &mut InstrumentRuntime,
    frames: usize,
    absolute_frame: u64,
    events: &[ProcessEvent],
) -> Vec<Vec<f32>> {
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
    runtime
        .process(ProcessBlock {
            frames,
            context: ProcessContext {
                absolute_frame,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events,
            input: &[],
            output: &mut output,
        })
        .expect("runtime process succeeds");
    vec![left, right]
}

fn render_sustain_blocks(block_size: usize) -> sonalloy_core::RenderedAudio {
    let definition = basic_generator_definition();
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid process spec"),
        },
    );
    let instrument = result.instrument.expect("sustain definition compiles");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 128,
            kind: ProcessEventKind::SustainPedal { down: true },
        },
        ScheduledEvent {
            absolute_frame: 256,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
        ScheduledEvent {
            absolute_frame: 512,
            kind: ProcessEventKind::SustainPedal { down: false },
        },
    ];
    render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames: 1_024,
            tail_frames: 0,
        },
        &events,
    )
    .expect("sustain render succeeds")
}

#[test]
fn sustain_release_is_independent_of_block_size() {
    let reference = render_sustain_blocks(64);

    for block_size in [1, 32, 257, 1_024] {
        let candidate = render_sustain_blocks(block_size);
        assert_eq!(candidate.channels.len(), 2);
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
        for (expected, actual) in reference.channels[1].iter().zip(&candidate.channels[1]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
    }
}

fn basic_generator_definition() -> InstrumentDefinition {
    let mut value = definition();
    value.layers[0].gain_db = 0.0;
    value.layers[0].envelope = AdsrDefinition {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain_level: 1.0,
        release_seconds: 0.01,
        attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
        decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        decay_depth_db: 60.0,
        declick: true,
    };
    value
}

#[test]
fn filter_parameter_ramp_audio_is_independent_of_host_blocks() {
    let source = basic_generator_definition();
    let render = |block_size| {
        let compiled = compile_instrument(
            &source,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("spec"),
            },
        )
        .instrument
        .expect("compiled");
        let parameter = compiled
            .parameter_handle("voice.processor.tone.cutoff")
            .expect("filter cutoff");
        let descriptor = compiled
            .parameter_descriptor(parameter)
            .expect("descriptor");
        let events = [
            ScheduledEvent {
                absolute_frame: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            },
            ScheduledEvent {
                absolute_frame: 7,
                kind: ProcessEventKind::ParameterRamp {
                    catalog_revision: compiled.parameter_catalog_revision(),
                    parameter,
                    from_normalized: descriptor.normalize(1_200.0).expect("from"),
                    to_normalized: descriptor.normalize(8000.0).expect("to"),
                    duration_frames: 96_003,
                },
            },
        ];
        render_instrument(
            &compiled,
            RenderRequest {
                sample_rate: 48_000.0,
                block_size,
                duration_frames: 96_011,
                tail_frames: 0,
            },
            &events,
        )
        .expect("render")
    };
    let reference = render(1);
    assert!(
        reference.channels[0]
            .iter()
            .any(|sample| sample.abs() > 1.0e-6)
    );
    for block_size in [32, 64, 257] {
        let candidate = render(block_size);
        for (expected, actual) in reference
            .channels
            .iter()
            .flatten()
            .zip(candidate.channels.iter().flatten())
        {
            // Span endpoints are single-precision, and a log-scaled cutoff
            // spreads their rounding over the sweep, so the multi-frame render
            // agrees with the per-frame render to roughly a millionth of full
            // scale.
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-5);
        }
    }
}

#[test]
fn short_log_scaled_parameter_ramp_is_independent_of_host_blocks() {
    // A short sweep that starts between quantum boundaries, so a span is cut
    // by both the ramp endpoint and the quantum grid.
    const RAMP_FRAME: u64 = 45;
    const RAMP_FRAMES: usize = 64;

    let source = basic_generator_definition();
    let render = |block_size| {
        let compiled = compile_instrument(
            &source,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("spec"),
            },
        )
        .instrument
        .expect("compiled");
        let parameter = compiled
            .parameter_handle("voice.processor.tone.cutoff")
            .expect("filter cutoff");
        let descriptor = compiled
            .parameter_descriptor(parameter)
            .expect("descriptor");
        let events = [
            ScheduledEvent {
                absolute_frame: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            },
            ScheduledEvent {
                absolute_frame: RAMP_FRAME,
                kind: ProcessEventKind::ParameterRamp {
                    catalog_revision: compiled.parameter_catalog_revision(),
                    parameter,
                    from_normalized: descriptor.normalize(8_000.0).expect("from"),
                    to_normalized: descriptor.normalize(6_400.0).expect("to"),
                    duration_frames: RAMP_FRAMES,
                },
            },
        ];
        render_instrument(
            &compiled,
            RenderRequest {
                sample_rate: 48_000.0,
                block_size,
                duration_frames: 512,
                tail_frames: 0,
            },
            &events,
        )
        .expect("render")
    };
    let reference = render(1);
    for block_size in [32, 64, 257] {
        let candidate = render(block_size);
        for (expected, actual) in reference
            .channels
            .iter()
            .flatten()
            .zip(candidate.channels.iter().flatten())
        {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
    }
}

#[test]
fn four_octave_pitch_sweeps_reach_audio_without_intermediate_clamping() {
    for sample_rate in [22_050_u32, 48_000, 96_000] {
        for direction in [-1.0_f32, 1.0] {
            let mut source = basic_generator_definition();
            source.voice_processors.clear();
            source.global_processors.clear();
            source.layers[0].processors.clear();
            source.layers[0].tuning_cents = if direction < 0.0 { 4_800.0 } else { 0.0 };
            if let GeneratorDefinition::Oscillator(oscillator) = &mut source.layers[0].generator {
                oscillator.waveform = OscillatorWaveform::Sine;
            }
            source.modulation = Some(serde_json::from_value(serde_json::json!({
                "sources": [{ "type": "mseg", "id": "sweep", "initial_value": 0.0,
                    "segments": [{ "duration": { "value": 1.0, "unit": "seconds" },
                        "target": 1.0, "curve": "linear" }] }],
                "routes": [
                    { "source": "sweep", "target": "layer.body.tuning",
                      "depth": { "value": direction * 2_400.0, "unit": "cents" }, "curve": "linear" },
                    { "source": "sweep", "target": "layer.body.tuning",
                      "depth": { "value": direction * 2_400.0, "unit": "cents" }, "curve": "linear" }
                ]
            })).expect("pitch sweep modulation"));
            let compiled = compile_instrument(
                &source,
                &CompileContext {
                    definition_base_dir: ".".into(),
                    process_spec: ProcessSpec::new(f64::from(sample_rate), 257, 0, 2)
                        .expect("spec"),
                },
            )
            .instrument
            .expect("wide pitch compiles");
            let tuning = compiled.layers[0].parameters.tuning;
            let (audio, trace) = render_breakdown(
                &compiled,
                RenderRequest {
                    sample_rate: f64::from(sample_rate),
                    block_size: 257,
                    duration_frames: u64::from(sample_rate) + 1,
                    tail_frames: 0,
                },
                &[ScheduledEvent {
                    absolute_frame: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 1,
                        note_number: 57,
                        velocity: 127,
                    },
                }],
                vec![tuning],
                sample_rate as usize / 4,
            )
            .expect("pitch sweep renders");

            for observation in &trace.parameters[0].observations {
                assert!(!observation.clamped);
                assert_relative_eq!(
                    observation.final_value,
                    observation.before_clamp,
                    epsilon = 0.001
                );
            }
            let early = &audio.channels[0][sample_rate as usize / 20..sample_rate as usize / 10];
            let late =
                &audio.channels[0][sample_rate as usize * 9 / 10..sample_rate as usize * 19 / 20];
            let crossings = |samples: &[f32]| {
                samples
                    .windows(2)
                    .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
                    .count()
            };
            let (high, low) = if direction < 0.0 {
                (crossings(early), crossings(late))
            } else {
                (crossings(late), crossings(early))
            };
            assert!(high > low * 8, "four-octave audio sweep: {high} vs {low}");
            assert!(
                audio
                    .channels
                    .iter()
                    .flatten()
                    .all(|sample| sample.is_finite())
            );
        }
    }
}

fn noise_definition(color: NoiseColor, correlation: f32, pan: f32) -> InstrumentDefinition {
    let mut value = basic_generator_definition();
    value.layers[0].pan = pan;
    value.layers[0].generator = GeneratorDefinition::Noise(NoiseDefinition {
        color,
        seed: 7,
        stereo_correlation: correlation,
    });
    value
}

fn pulse_definition(with_modulation: bool) -> InstrumentDefinition {
    let mut value = basic_generator_definition();
    value.layers[0].generator = GeneratorDefinition::Oscillator(OscillatorDefinition {
        waveform: OscillatorWaveform::Pulse { pulse_width: 0.25 },
        phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
        phase: 0.0,
        hard_sync: None,
        waveshaping: None,
        phase_distortion: None,
        wavefold: None,
        feedback: None,
        unison: None,
        nonlinear_scope: sonalloy_schema::definition::NonlinearScopeDefinition::default(),
    });
    if with_modulation {
        value.modulation = Some(ModulationDefinition {
            sources: vec![ModulationSourceDefinition::Lfo(LfoDefinition {
                id: "pwm_lfo".to_owned(),
                waveform: LfoWaveform::Sine,
                rate: sonalloy_schema::definition::ModulationRateDefinition {
                    value: 2.0,
                    unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                },
                phase: 0.0,
                phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
            })],
            routes: vec![ModulationRouteDefinition {
                source: "pwm_lfo".to_owned(),
                target: "layer.body.generator.pulse_width".to_owned(),
                depth: ModulationDepthDefinition {
                    value: 0.45,
                    unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                },
                curve: ModulationCurve::Linear,
                depth_control: None,
            }],
        });
    }
    value
}

fn render_basic_generator(
    definition: &InstrumentDefinition,
    block_size: usize,
    duration_frames: usize,
) -> sonalloy_core::RenderedAudio {
    let instrument = compile_instrument(
        definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("basic generator compiles");
    render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames: u64::try_from(duration_frames).expect("duration fits in u64"),
            tail_frames: 0,
        },
        &[
            ScheduledEvent {
                absolute_frame: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 11,
                    note_number: 60,
                    velocity: 100,
                },
            },
            ScheduledEvent {
                absolute_frame: u64::try_from(duration_frames / 2)
                    .expect("event frame fits in u64"),
                kind: ProcessEventKind::NoteOff { note_id: 11 },
            },
        ],
    )
    .expect("basic generator render succeeds")
}
#[test]
fn trace_enabled_render_matches_audio_and_reports_selected_routes() {
    let mut definition = definition();
    definition.modulation = Some(ModulationDefinition {
        sources: Vec::new(),
        routes: vec![ModulationRouteDefinition {
            source: "velocity".to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 6.0,
                unit: sonalloy_schema::parameter::ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let compiled = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("trace definition compiles");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 7,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 192,
            kind: ProcessEventKind::NoteOff { note_id: 7 },
        },
    ];
    let request = RenderRequest {
        sample_rate: 48_000.0,
        block_size: 257,
        duration_frames: 256,
        tail_frames: 0,
    };
    let plain = render_instrument(&compiled, request, &events).expect("ordinary render");
    let (traced, report) = render_breakdown(
        &compiled,
        request,
        &events,
        vec![
            compiled
                .parameter_handle("layer.body.gain")
                .expect("gain handle"),
        ],
        64,
    )
    .expect("trace render");

    for (plain_channel, traced_channel) in plain.channels.iter().zip(&traced.channels) {
        for (plain_sample, traced_sample) in plain_channel.iter().zip(traced_channel) {
            assert_relative_eq!(*plain_sample, *traced_sample, epsilon = 1.0e-6);
        }
    }
    let observations = &report.parameters[0].observations;
    assert!(
        observations
            .iter()
            .any(|observation| observation.frame == 1)
    );
    assert!(
        observations
            .iter()
            .any(|observation| observation.frame == 64)
    );
    let routed = observations
        .iter()
        .find(|observation| observation.voice.is_some())
        .expect("active voice observation");
    assert_eq!(
        routed.routes[0].depth.unit,
        sonalloy_schema::parameter::ModulationUnit::Decibels
    );
    assert!(routed.routes[0].contribution.value > 0.0);
}

#[test]
fn macro_trace_is_instrument_scoped() {
    let mut definition = definition();
    definition.macros = vec![MacroDefinition {
        id: "motion".to_owned(),
        name: "Motion".to_owned(),
        default: 0.25,
    }];
    let compiled = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("macro definition compiles");
    let macro_handle = compiled
        .parameter_handle("macro.motion")
        .expect("macro handle");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 64,
                velocity: 100,
            },
        },
    ];

    let (_, report) = render_breakdown(
        &compiled,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 128,
            tail_frames: 0,
        },
        &events,
        vec![macro_handle],
        64,
    )
    .expect("macro trace render");

    let observations = &report.parameters[0].observations;
    assert_ne!(
        observations.as_slice(),
        [] as [sonalloy_runtime::trace::TraceObservation; 0]
    );
    assert!(
        observations
            .iter()
            .all(|observation| observation.voice.is_none())
    );
}

#[test]
fn trace_limit_is_checked_before_building_periodic_boundaries() {
    let instrument = compile_instrument(
        &definition(),
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("reference Definition compiles");
    let handle = instrument
        .parameter_handle("layer.body.gain")
        .expect("gain handle");
    let error = render_breakdown(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: u64::try_from(MAX_TRACE_OBSERVATIONS + 1).expect("test duration fits"),
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }],
        vec![handle],
        1,
    )
    .expect_err("trace should be rejected by the observation limit");
    match error {
        RenderError::TraceLimitExceeded { estimated, limit } => {
            assert!(estimated > limit);
            assert_eq!(limit, MAX_TRACE_OBSERVATIONS);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn trace_final_matches_the_filter_effective_cutoff_limit() {
    let mut definition = basic_generator_definition();
    definition.layers[0].processors = vec![ProcessorDefinition::Filter(
        sonalloy_schema::definition::FilterProcessorDefinition {
            id: "tone".to_owned(),
            mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
            cutoff_hz: 1_000.0,
            resonance: 0.0,
        },
    )];
    definition.modulation = Some(ModulationDefinition {
        sources: Vec::new(),
        routes: vec![ModulationRouteDefinition {
            source: "velocity".to_owned(),
            target: "layer.body.processor.tone.cutoff".to_owned(),
            depth: ModulationDepthDefinition {
                value: 9.0,
                unit: sonalloy_schema::parameter::ModulationUnit::Octaves,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(20_000.0, 64, 0, 2).expect("valid process spec"),
        },
    );
    assert!(
        result.instrument.is_some(),
        "compile diagnostics: {:?}",
        result.diagnostics
    );
    let compiled = result.instrument.expect("filter definition compiles");
    let cutoff = compiled
        .parameter_handle("layer.body.processor.tone.cutoff")
        .expect("cutoff handle");
    let (_, report) = render_breakdown(
        &compiled,
        RenderRequest {
            sample_rate: 20_000.0,
            block_size: 64,
            duration_frames: 2,
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }],
        vec![cutoff],
        2,
    )
    .expect("filter trace render");
    let active = report.parameters[0]
        .observations
        .iter()
        .filter(|observation| observation.voice.is_some())
        .collect::<Vec<_>>();
    assert_ne!(
        active.as_slice(),
        [] as [&sonalloy_runtime::trace::TraceObservation; 0]
    );
    assert!(active.iter().all(|observation| {
        observation.before_clamp > 9_000.0 && (observation.final_value - 9_000.0).abs() < 1.0e-4
    }));
}

#[test]
fn every_noise_color_renders_audible_audio() {
    for color in [NoiseColor::White, NoiseColor::Pink, NoiseColor::Brown] {
        let audio = render_basic_generator(&noise_definition(color, 0.5, 0.0), 257, 2_048);
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite()),
            "{color:?} generated a non-finite sample"
        );
        assert!(
            audio.channels[0].iter().any(|sample| sample.abs() > 0.001),
            "{color:?} generated silence"
        );
    }
}

#[test]
fn noise_stereo_correlation_reaches_the_rendered_channels() {
    let correlated =
        render_basic_generator(&noise_definition(NoiseColor::White, 1.0, 0.0), 257, 2_048);
    assert_eq!(correlated.channels[0], correlated.channels[1]);

    let independent =
        render_basic_generator(&noise_definition(NoiseColor::White, 0.0, 0.0), 257, 2_048);
    assert!(
        independent.channels[0]
            .iter()
            .zip(&independent.channels[1])
            .any(|(left, right)| left.to_bits() != right.to_bits())
    );
}

#[test]
fn stereo_layer_processors_and_balance_preserve_the_generator_contract() {
    let mut definition = noise_definition(NoiseColor::White, 1.0, 0.0);
    definition.layers[0].processors = vec![
        ProcessorDefinition::Filter(sonalloy_schema::definition::FilterProcessorDefinition {
            id: "tone".to_owned(),
            mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
            cutoff_hz: 8_000.0,
            resonance: 0.1,
        }),
        ProcessorDefinition::Drive(DriveProcessorDefinition {
            id: "drive".to_owned(),
            amount: 0.2,
            mix: 0.4,
            topology: sonalloy_schema::definition::DriveTopologyDefinition::default(),
            oversampling: sonalloy_schema::definition::OversamplingModeDefinition::default(),
            pre_high_pass_hz: 20.0,
            post_low_pass_hz: 18_000.0,
        }),
    ];
    let centered = render_basic_generator(&definition, 257, 2_048);
    assert_eq!(centered.channels[0], centered.channels[1]);

    definition.layers[0].pan = -1.0;
    let left = render_basic_generator(&definition, 257, 2_048);
    assert!(left.channels[0].iter().any(|sample| sample.abs() > 0.01));
    assert!(left.channels[1].iter().all(|sample| sample.abs() < 1.0e-6));

    definition.layers[0].pan = 1.0;
    let right = render_basic_generator(&definition, 257, 2_048);
    assert!(right.channels[0].iter().all(|sample| sample.abs() < 1.0e-6));
    assert!(right.channels[1].iter().any(|sample| sample.abs() > 0.01));
}

#[test]
fn existing_lfo_modulation_controls_pulse_width() {
    let static_audio = render_basic_generator(&pulse_definition(false), 257, 4_096);
    let pwm_audio = render_basic_generator(&pulse_definition(true), 257, 4_096);
    assert!(
        pwm_audio
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    let difference = static_audio.channels[0]
        .iter()
        .zip(&pwm_audio.channels[0])
        .map(|(static_sample, pwm_sample)| f64::from((*static_sample - pwm_sample).abs()))
        .sum::<f64>();
    assert!(difference > 1.0);
}

#[test]
fn moving_hybrid_routes_cover_the_reference_signal_paths() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/moving-hybrid-pad.json");
    let definition: InstrumentDefinition = serde_json::from_str(
        &std::fs::read_to_string(path).expect("moving hybrid Definition exists"),
    )
    .expect("moving hybrid Definition parses");
    let routes = &definition
        .modulation
        .as_ref()
        .expect("moving hybrid modulation")
        .routes;
    for expected in [
        ("velocity", "layer.attack.gain"),
        ("velocity", "layer.body.gain"),
        ("voice_pan", "layer.attack.pan"),
        ("filter_motion", "layer.attack.pan"),
        ("pitch_motion", "layer.body.tuning"),
        ("filter_motion", "voice.processor.tone.cutoff"),
        ("key_tracking", "voice.processor.tone.cutoff"),
        ("mod_wheel", "voice.processor.tone.cutoff"),
    ] {
        assert!(
            routes
                .iter()
                .any(|route| (route.source.as_str(), route.target.as_str()) == expected),
            "missing route {} -> {}",
            expected.0,
            expected.1
        );
    }
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata/instruments"),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    assert!(result.instrument.is_some(), "moving hybrid should compile");
    assert!(result.diagnostics.iter().all(|diagnostic| {
        diagnostic.severity != sonalloy_schema::diagnostics::DiagnosticSeverity::Error
    }));
}

fn harmonic_formant_hybrid_reference() -> (InstrumentDefinition, PathBuf) {
    let definition_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/harmonic-formant-hybrid-reference.json");
    let definition: InstrumentDefinition = serde_json::from_str(
        &std::fs::read_to_string(&definition_path).expect("harmonic formant hybrid exists"),
    )
    .expect("harmonic formant hybrid parses");
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    (definition, base_dir)
}

fn assert_harmonic_formant_hybrid_structure(definition: &InstrumentDefinition) {
    assert_eq!(definition.layers.len(), 4);
    assert!(matches!(
        &definition.layers[0].generator,
        sonalloy_schema::definition::GeneratorDefinition::Formant(_)
    ));
    assert!(matches!(
        &definition.layers[1].generator,
        sonalloy_schema::definition::GeneratorDefinition::Additive(_)
    ));
    assert!(matches!(
        &definition.layers[2].generator,
        sonalloy_schema::definition::GeneratorDefinition::Sample(_)
    ));
    assert!(matches!(
        &definition.layers[3].generator,
        sonalloy_schema::definition::GeneratorDefinition::Noise(_)
    ));
    assert_eq!(definition.voice_processors.len(), 2);
    assert_eq!(definition.global_processors.len(), 2);
    let routes = &definition
        .modulation
        .as_ref()
        .expect("hybrid modulation")
        .routes;
    for expected in [
        (
            "vowel_motion",
            "layer.voice.generator.formant_vowel_position",
        ),
        (
            "brightness_motion",
            "layer.voice.generator.formant_spectral_tilt",
        ),
        ("formant_breath", "layer.voice.generator.formant_throat"),
        ("mod_wheel", "layer.voice.generator.formant_shift"),
        ("vowel_motion", "voice.processor.voice_tone.cutoff"),
        ("mod_wheel", "global.processor.space.mix"),
        ("aftertouch", "global.processor.echo.mix"),
    ] {
        assert!(
            routes
                .iter()
                .any(|route| (route.source.as_str(), route.target.as_str()) == expected),
            "missing route {} -> {}",
            expected.0,
            expected.1
        );
    }
}

fn render_harmonic_formant_hybrid(
    definition: &InstrumentDefinition,
    base_dir: &std::path::Path,
    block_size: usize,
) -> sonalloy_core::RenderedAudio {
    let result = compile_instrument(
        definition,
        &CompileContext {
            definition_base_dir: base_dir.to_path_buf(),
            process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid spec"),
        },
    );
    let instrument = result.instrument.expect("hybrid compiles");
    let catalog_revision = instrument.parameter_catalog_revision();
    assert!(
        result
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity
                != sonalloy_schema::diagnostics::DiagnosticSeverity::Error)
    );
    assert_eq!(instrument.layers.len(), 4);
    assert_eq!(instrument.voice_processors.len(), 2);
    assert_eq!(instrument.global_processors.len(), 2);
    for parameter in [
        "layer.voice.generator.formant_vowel_position",
        "layer.voice.generator.formant_shift",
        "layer.voice.generator.formant_throat",
        "layer.voice.generator.formant_spectral_tilt",
        "voice.processor.voice_tone.cutoff",
        "global.processor.space.mix",
    ] {
        assert!(
            instrument.parameter_handle(parameter).is_some(),
            "missing compiled parameter {parameter}"
        );
    }
    let formant_shift = instrument
        .parameter_handle("layer.voice.generator.formant_shift")
        .expect("formant shift handle");
    render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames: 10_240,
            tail_frames: 2_048,
        },
        &[
            ScheduledEvent {
                absolute_frame: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 112,
                },
            },
            ScheduledEvent {
                absolute_frame: 2_048,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision,
                    parameter: formant_shift,
                    normalized: 0.75,
                },
            },
            ScheduledEvent {
                absolute_frame: 4_096,
                kind: ProcessEventKind::ModWheel { value: 0.8 },
            },
            ScheduledEvent {
                absolute_frame: 6_144,
                kind: ProcessEventKind::Aftertouch { value: 0.7 },
            },
            ScheduledEvent {
                absolute_frame: 8_192,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            },
        ],
    )
    .expect("hybrid render succeeds")
}

fn process_harmonic_formant_hybrid(
    runtime: &mut InstrumentRuntime,
    events: &[ProcessEvent],
) -> Vec<Vec<f32>> {
    let mut left = vec![0.0_f32; 256];
    let mut right = vec![0.0_f32; 256];
    let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
    runtime
        .process(ProcessBlock {
            frames: 256,
            context: ProcessContext {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events,
            input: &[],
            output: &mut output,
        })
        .expect("hybrid process succeeds");
    vec![left, right]
}

#[test]
fn harmonic_formant_hybrid_integrates_generators_processors_and_modulation() {
    let (definition, base_dir) = harmonic_formant_hybrid_reference();
    assert_harmonic_formant_hybrid_structure(&definition);

    let reference = render_harmonic_formant_hybrid(&definition, &base_dir, 32);
    assert!(
        reference
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert!(
        reference
            .channels
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.01)
    );
    for block_size in [64, 257, 1_024] {
        let candidate = render_harmonic_formant_hybrid(&definition, &base_dir, block_size);
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-5);
        }
        for (expected, actual) in reference.channels[1].iter().zip(&candidate.channels[1]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-5);
        }
    }
    let fresh = render_harmonic_formant_hybrid(&definition, &base_dir, 257);
    assert_eq!(
        fresh.channels,
        render_harmonic_formant_hybrid(&definition, &base_dir, 257).channels
    );

    let compiled = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
        },
    )
    .instrument
    .expect("hybrid compiles for reset");
    let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
    let event = [ProcessEvent {
        sample_offset: 0,
        kind: ProcessEventKind::NoteOn {
            note_id: 3,
            note_number: 60,
            velocity: 112,
        },
    }];
    let mut runtime = compiled.instantiate();
    runtime.prepare(spec).expect("hybrid runtime prepares");
    runtime.activate().expect("hybrid runtime activates");
    let first = process_harmonic_formant_hybrid(&mut runtime, &event);
    runtime.reset().expect("hybrid runtime resets");
    let reset = process_harmonic_formant_hybrid(&mut runtime, &event);
    assert_eq!(first, reset);
    let mut fresh_runtime = compiled.instantiate();
    fresh_runtime
        .prepare(spec)
        .expect("fresh hybrid runtime prepares");
    fresh_runtime
        .activate()
        .expect("fresh hybrid runtime activates");
    assert_eq!(
        reset,
        process_harmonic_formant_hybrid(&mut fresh_runtime, &event)
    );
}

#[test]
fn expressive_reference_renders_at_supported_sample_rates() {
    let definition_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/expressive-hybrid-lead.json");
    let definition: InstrumentDefinition = serde_json::from_str(
        &std::fs::read_to_string(&definition_path).expect("expressive Definition exists"),
    )
    .expect("expressive Definition parses");
    let definition_base_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    for sample_rate in [44_100.0, 48_000.0, 96_000.0] {
        let process_spec = ProcessSpec::new(sample_rate, 257, 0, 2).expect("valid process spec");
        let instrument = compile_instrument(
            &definition,
            &CompileContext {
                definition_base_dir: definition_base_dir.clone(),
                process_spec,
            },
        )
        .instrument
        .expect("expressive Definition compiles");
        let audio = render_instrument(
            &instrument,
            RenderRequest {
                sample_rate,
                block_size: 257,
                duration_frames: 4_096,
                tail_frames: 0,
            },
            &[
                ScheduledEvent {
                    absolute_frame: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 1,
                        note_number: 60,
                        velocity: 112,
                    },
                },
                ScheduledEvent {
                    absolute_frame: 2_048,
                    kind: ProcessEventKind::NoteOff { note_id: 1 },
                },
            ],
        )
        .expect("reference render succeeds");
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
                .any(|sample| sample.abs() > 0.01)
        );
    }
}

fn render_expressive_blocks(block_size: usize) -> sonalloy_core::RenderedAudio {
    let definition_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/expressive-hybrid-lead.json");
    let definition: InstrumentDefinition = serde_json::from_str(
        &std::fs::read_to_string(&definition_path).expect("expressive Definition exists"),
    )
    .expect("expressive Definition parses");
    let definition_base_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let instrument = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir,
            process_spec: ProcessSpec::new(48_000.0, block_size, 0, 2).expect("valid spec"),
        },
    )
    .instrument
    .expect("expressive Definition compiles");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 112,
            },
        },
        ScheduledEvent {
            absolute_frame: 12_000,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: instrument.parameter_catalog_revision(),
                parameter: instrument
                    .parameter_handle("voice.processor.tone.cutoff")
                    .expect("filter cutoff parameter exists"),
                normalized: 0.62,
            },
        },
        ScheduledEvent {
            absolute_frame: 24_000,
            kind: ProcessEventKind::ModWheel { value: 0.8 },
        },
        ScheduledEvent {
            absolute_frame: 36_000,
            kind: ProcessEventKind::PitchBend { value: 0.5 },
        },
        ScheduledEvent {
            absolute_frame: 48_000,
            kind: ProcessEventKind::Aftertouch { value: 0.75 },
        },
        ScheduledEvent {
            absolute_frame: 72_000,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
    ];
    render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames: 80_000,
            tail_frames: 0,
        },
        &events,
    )
    .expect("expressive render succeeds")
}

#[test]
fn dynamic_events_are_stable_across_block_sizes() {
    let reference = render_expressive_blocks(64);
    for candidate in [
        render_expressive_blocks(257),
        render_expressive_blocks(1024),
    ] {
        assert!(
            candidate
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        for (left, right) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*left, *right, epsilon = 1.0e-3);
        }
        for (left, right) in reference.channels[1].iter().zip(&candidate.channels[1]) {
            assert_relative_eq!(*left, *right, epsilon = 1.0e-3);
        }
    }
}

fn absolute_energy(samples: &[f32]) -> f64 {
    samples
        .iter()
        .map(|sample| f64::from(sample.abs()))
        .sum::<f64>()
        / f64::from(u32::try_from(samples.len()).expect("sample count fits in u32"))
}

#[test]
fn parameter_change_updates_the_compiled_target_after_smoothing() {
    let instrument = compile_instrument(
        &definition(),
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
        },
    )
    .instrument
    .expect("reference Definition compiles");
    let gain = instrument
        .parameter_handle("layer.body.gain")
        .expect("gain parameter exists");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 11,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 128,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: instrument.parameter_catalog_revision(),
                parameter: gain,
                normalized: 1.0,
            },
        },
    ];
    let audio = render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 768,
            tail_frames: 0,
        },
        &events,
    )
    .expect("dynamic render succeeds");
    assert!(
        audio
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    let before = absolute_energy(&audio.channels[0][64..128]);
    let after = absolute_energy(&audio.channels[0][512..576]);
    assert!(
        after > before * 3.0,
        "parameter change did not reach the target"
    );
}

#[test]
fn deterministic_random_route_repeats_across_runtime_instances() {
    let mut source = definition();
    source.modulation = Some(ModulationDefinition {
        sources: vec![ModulationSourceDefinition::Random(RandomDefinition {
            id: "random_pan".to_owned(),
            seed: 42,
        })],
        routes: vec![ModulationRouteDefinition {
            source: "random_pan".to_owned(),
            target: "layer.body.pan".to_owned(),
            depth: ModulationDepthDefinition {
                value: 2.0,
                unit: sonalloy_schema::parameter::ModulationUnit::Pan,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let context = CompileContext {
        definition_base_dir: ".".into(),
        process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
    };
    let compiled = compile_instrument(&source, &context)
        .instrument
        .expect("random route compiles");
    let events = [ScheduledEvent {
        absolute_frame: 0,
        kind: ProcessEventKind::NoteOn {
            note_id: 17,
            note_number: 60,
            velocity: 100,
        },
    }];
    let request = RenderRequest {
        sample_rate: 48_000.0,
        block_size: 257,
        duration_frames: 256,
        tail_frames: 0,
    };
    let first = render_instrument(&compiled, request, &events).expect("first render");
    let second = render_instrument(&compiled, request, &events).expect("second render");
    assert_eq!(first, second);
}

fn hybrid_definition() -> InstrumentDefinition {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/metallic-hybrid.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("hybrid Definition exists"))
        .expect("hybrid Definition parses")
}

const METAL_HIT_HASH: &str = "ecebbaa000ad97f19d659b4c7b42313ae47889b54191b85e6da0e8471979635c";

#[allow(clippy::too_many_arguments)]
fn sample_zone(
    id: &str,
    asset_path: &str,
    key_min: u8,
    key_max: u8,
    velocity_min: u8,
    velocity_max: u8,
    round_robin_group: Option<&str>,
    start_seconds: f32,
    end_seconds: f32,
) -> SampleZoneDefinition {
    SampleZoneDefinition {
        id: id.to_owned(),
        asset: AssetReference {
            path: asset_path.to_owned(),
            sha256: Some(METAL_HIT_HASH.to_owned()),
        },
        root_note: 60,
        pitch_tracking: true,
        gain_db: 0.0,
        key_min,
        key_max,
        velocity_min,
        velocity_max,
        round_robin_group: round_robin_group.map(str::to_owned),
        playback: SampleZonePlaybackDefinition {
            region: sonalloy_schema::definition::SampleRegionDefinition {
                start_seconds,
                end_seconds: Some(end_seconds),
            },
            direction: sonalloy_schema::definition::SamplePlaybackDirection::Forward,
            r#loop: None,
            time: sonalloy_schema::definition::SampleTimeDefinition::Resample,
        },
    }
}

fn sample_only_definition(zones: Vec<SampleZoneDefinition>) -> InstrumentDefinition {
    let mut value = hybrid_definition();
    value.layers.truncate(1);
    value.layers[0].gain_db = 0.0;
    value.layers[0].envelope = AdsrDefinition {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain_level: 1.0,
        release_seconds: 0.01,
        attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
        decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        decay_depth_db: 60.0,
        declick: true,
    };
    if let Some(modulation) = &mut value.modulation {
        modulation.routes.clear();
    }
    if let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator {
        sample.zones = zones;
    } else {
        panic!("hybrid attack layer must be a sample");
    }
    value
}

fn processed_hybrid_definition() -> InstrumentDefinition {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/processed-hybrid.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("processed hybrid exists"))
        .expect("processed hybrid parses")
}

#[test]
fn processed_hybrid_compiles_all_processor_scopes_and_keeps_a_global_tail() {
    let definition = processed_hybrid_definition();
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    let instrument = result.instrument.expect("processed hybrid compiles");

    assert_eq!(instrument.layers[0].processors.len(), 2);
    assert_eq!(instrument.layers[1].processors.len(), 2);
    assert_eq!(instrument.voice_processors.len(), 2);
    assert_eq!(instrument.global_processors.len(), 2);
    assert!(
        instrument
            .parameter_handle("layer.body.processor.body_drive.amount")
            .is_some()
    );
    assert!(
        instrument
            .parameter_handle("global.processor.space.mix")
            .is_some()
    );

    let audio = render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 96_000,
            tail_frames: 48_000,
        },
        &[
            ScheduledEvent {
                absolute_frame: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 112,
                },
            },
            ScheduledEvent {
                absolute_frame: 48_000,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            },
        ],
    )
    .expect("processed hybrid render succeeds");

    assert!(
        audio
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert!(audio.channels[0].iter().any(|sample| sample.abs() > 0.01));
    assert!(
        audio.channels[0][96_000..]
            .iter()
            .any(|sample| sample.abs() > 1.0e-6)
    );
}

#[test]
fn hybrid_layers_share_one_voice_and_render_the_sample_layer() {
    let definition = hybrid_definition();
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let instrument = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("hybrid compiles");
    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 7,
                note_number: 60,
                velocity: 110,
            },
        },
        ScheduledEvent {
            absolute_frame: 4_800,
            kind: ProcessEventKind::NoteOff { note_id: 7 },
        },
    ];
    let request = RenderRequest {
        sample_rate: 48_000.0,
        block_size: 257,
        duration_frames: 24_000,
        tail_frames: 24_000,
    };
    let audio = render_instrument(&instrument, request, &events).expect("hybrid render");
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
            .any(|sample| sample.abs() > 0.01)
    );

    let mut without_sample = definition.clone();
    for layer in &mut without_sample.layers {
        if matches!(layer.generator, GeneratorDefinition::Sample(_)) {
            layer.enabled = false;
        }
    }
    let reference = compile_instrument(
        &without_sample,
        &CompileContext {
            definition_base_dir: "../../testdata/instruments".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("sample-free hybrid compiles");
    let without_sample =
        render_instrument(&reference, request, &events).expect("oscillator-only render");
    assert!(
        audio.channels[0]
            .iter()
            .zip(&without_sample.channels[0])
            .any(|(hybrid, oscillator_only)| (hybrid - oscillator_only).abs() > 1.0e-4),
        "the prepared sample layer must contribute audio"
    );
}

#[test]
fn release_sample_layer_waits_for_actual_release_with_sustain() {
    let mut definition = sample_only_definition(vec![sample_zone(
        "release",
        "../../testdata/assets/metal-hit.wav",
        0,
        127,
        1,
        127,
        None,
        0.0,
        0.08,
    )]);
    definition.layers[0].trigger.event = sonalloy_schema::definition::LayerTriggerEvent::NoteOff;
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let instrument = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 512, 0, 2).expect("valid spec"),
        },
    )
    .instrument
    .expect("release sample compiles");
    let mut runtime = instrument.instantiate();
    runtime
        .prepare(ProcessSpec::new(48_000.0, 512, 0, 2).expect("valid spec"))
        .expect("release sample prepares");
    runtime.activate().expect("release sample activates");

    let note_on = [ProcessEvent {
        sample_offset: 0,
        kind: ProcessEventKind::NoteOn {
            note_id: 9,
            note_number: 60,
            velocity: 100,
        },
    }];
    let armed = process_runtime(&mut runtime, 128, 0, &note_on);
    assert_eq!(
        runtime.voice_state(0),
        Some(sonalloy_runtime::VoiceState::Active)
    );
    assert!(armed.iter().flatten().all(|sample| sample.abs() < 1.0e-12));

    let sustain_and_note_off = [
        ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::SustainPedal { down: true },
        },
        ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOff { note_id: 9 },
        },
    ];
    let held = process_runtime(&mut runtime, 512, 128, &sustain_and_note_off);
    assert_eq!(
        runtime.voice_state(0),
        Some(sonalloy_runtime::VoiceState::Active)
    );
    assert!(held.iter().flatten().all(|sample| sample.abs() < 1.0e-12));

    let pedal_up = [ProcessEvent {
        sample_offset: 0,
        kind: ProcessEventKind::SustainPedal { down: false },
    }];
    let release = process_runtime(&mut runtime, 512, 640, &pedal_up);
    assert_eq!(
        runtime.voice_state(0),
        Some(sonalloy_runtime::VoiceState::Releasing)
    );
    assert!(release.iter().flatten().all(|sample| sample.is_finite()));
    assert!(release[0].iter().any(|sample| sample.abs() > 1.0e-6));
}

#[test]
fn sample_zone_mapping_and_asset_cache_select_by_key_and_share_preparation() {
    let definition = sample_only_definition(vec![
        sample_zone(
            "low",
            "../../testdata/assets/metal-hit.wav",
            0,
            60,
            1,
            127,
            None,
            0.0,
            0.08,
        ),
        sample_zone(
            "high",
            "../../testdata/assets/metal-hit.wav",
            61,
            127,
            1,
            127,
            None,
            0.08,
            0.16,
        ),
    ]);
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    let instrument = result.instrument.expect("mapped sample compiles");
    let sonalloy_runtime::ir::CompiledGenerator::Sample(sample) = &instrument.layers[0].generator
    else {
        panic!("sample layer compiles as a sample generator");
    };
    assert_eq!(sample.zones.len(), 2);
    assert!(
        sample
            .zones
            .iter()
            .all(sonalloy_runtime::ir::CompiledSampleZone::is_enabled)
    );
    assert!(Arc::ptr_eq(
        sample.zones[0].source.as_ref().expect("low source"),
        sample.zones[1].source.as_ref().expect("high source")
    ));

    let low = render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 512,
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }],
    )
    .expect("low zone renders");
    let high = render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 512,
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 61,
                velocity: 100,
            },
        }],
    )
    .expect("high zone renders");
    let difference = low.channels[0]
        .iter()
        .zip(&high.channels[0])
        .map(|(left, right)| f64::from((*left - *right).abs()))
        .sum::<f64>();
    assert!(difference > 0.1, "key mapping did not change the region");
}

#[test]
#[allow(clippy::too_many_lines)]
fn sample_pitch_tracking_note_off_and_zone_gain_follow_the_selected_zone() {
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let render = |source: &InstrumentDefinition,
                  note_number: u8,
                  note_off_frame: Option<u64>,
                  duration_frames: usize| {
        let instrument = compile_instrument(
            source,
            &CompileContext {
                definition_base_dir: base_dir.clone(),
                process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
            },
        )
        .instrument
        .expect("sample definition compiles");
        let mut events = vec![ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number,
                velocity: 100,
            },
        }];
        if let Some(absolute_frame) = note_off_frame {
            events.push(ScheduledEvent {
                absolute_frame,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            });
        }
        render_instrument(
            &instrument,
            RenderRequest {
                sample_rate: 48_000.0,
                block_size: 257,
                duration_frames: duration_frames.try_into().expect("frame count fits u64"),
                tail_frames: 0,
            },
            &events,
        )
        .expect("sample render succeeds")
    };
    let sample_definition = || {
        sample_only_definition(vec![sample_zone(
            "main",
            "../../testdata/assets/metal-hit.wav",
            0,
            127,
            1,
            127,
            None,
            0.0,
            0.08,
        )])
    };

    let tracked = sample_definition();
    let tracked_root = render(&tracked, 60, None, 1024);
    let tracked_octave = render(&tracked, 72, None, 1024);
    assert_ne!(tracked_root.channels, tracked_octave.channels);

    let mut fixed = sample_definition();
    let GeneratorDefinition::Sample(sample) = &mut fixed.layers[0].generator else {
        unreachable!();
    };
    sample.zones[0].pitch_tracking = false;
    let fixed_root = render(&fixed, 60, None, 1024);
    let fixed_octave = render(&fixed, 72, None, 1024);
    assert_eq!(fixed_root.channels, fixed_octave.channels);

    let mut fixed_stretched = fixed.clone();
    let GeneratorDefinition::Sample(sample) = &mut fixed_stretched.layers[0].generator else {
        unreachable!();
    };
    sample.zones[0].playback.time =
        sonalloy_schema::definition::SampleTimeDefinition::FixedStretch {
            ratio: 1.0,
            stretch: sonalloy_schema::definition::SampleStretchOptions::default(),
        };
    let stretched_root = render(&fixed_stretched, 60, None, 32_000);
    let stretched_octave = render(&fixed_stretched, 72, None, 32_000);
    assert!(
        stretched_root.channels[0]
            .iter()
            .any(|value| value.abs() > 1.0e-5)
    );
    assert_eq!(stretched_root.channels, stretched_octave.channels);

    let gain = 10.0_f32.powf(6.0 / 20.0);
    let mut stretch_gain_reference = fixed_stretched.clone();
    stretch_gain_reference.voice_processors.clear();
    let stretch_gain_reference = render(&stretch_gain_reference, 60, None, 32_000);
    let mut stretched_louder_definition = fixed_stretched.clone();
    stretched_louder_definition.voice_processors.clear();
    let GeneratorDefinition::Sample(sample) = &mut stretched_louder_definition.layers[0].generator
    else {
        unreachable!();
    };
    sample.zones[0].gain_db = 6.0;
    let stretched_louder = render(&stretched_louder_definition, 60, None, 32_000);
    for (actual, original) in stretched_louder.channels[0]
        .iter()
        .zip(&stretch_gain_reference.channels[0])
    {
        assert_relative_eq!(*actual, *original * gain, epsilon = 2.0e-5);
    }

    let mut tuned = fixed.clone();
    tuned.layers[0].tuning_cents = 100.0;
    let tuned_output = render(&tuned, 60, None, 1024);
    assert_ne!(fixed_root.channels, tuned_output.channels);

    let mut gain_reference = tracked.clone();
    gain_reference.voice_processors.clear();
    let gain_reference = render(&gain_reference, 60, None, 1024);
    let mut louder = tracked.clone();
    louder.voice_processors.clear();
    let GeneratorDefinition::Sample(sample) = &mut louder.layers[0].generator else {
        unreachable!();
    };
    sample.zones[0].gain_db = 6.0;
    let louder_output = render(&louder, 60, None, 1024);
    for (actual, original) in louder_output.channels[0]
        .iter()
        .zip(&gain_reference.channels[0])
    {
        assert_relative_eq!(*actual, *original * gain, epsilon = 2.0e-5);
    }

    let mut one_shot = sample_definition();
    let GeneratorDefinition::Sample(sample) = &mut one_shot.layers[0].generator else {
        unreachable!();
    };
    sample.note_off_behavior = sonalloy_schema::definition::SampleNoteOffBehavior::Ignore;
    let held = render(&one_shot, 60, None, 4096);
    let short_gate = render(&one_shot, 60, Some(64), 4096);
    let release = render(&tracked, 60, Some(64), 20_000);
    assert_eq!(held.channels, short_gate.channels);
    assert!(
        short_gate.channels[0][1_024..2_000]
            .iter()
            .any(|value| value.abs() > 1.0e-5)
    );
    assert!(
        release.channels[0][16_384..]
            .iter()
            .all(|value| value.abs() < 1.0e-8)
    );

    let mut stretched_one_shot = fixed_stretched;
    let GeneratorDefinition::Sample(sample) = &mut stretched_one_shot.layers[0].generator else {
        unreachable!();
    };
    sample.note_off_behavior = sonalloy_schema::definition::SampleNoteOffBehavior::Ignore;
    let stretched_held = render(&stretched_one_shot, 60, None, 32_000);
    let stretched_short_gate = render(&stretched_one_shot, 60, Some(64), 32_000);
    assert_eq!(stretched_held.channels, stretched_short_gate.channels);
}

fn render_monophonic_sample(
    pitch_tracking: bool,
    portamento: Option<PortamentoDefinition>,
    tuning_cents: f32,
    modulation_depth: Option<f32>,
) -> sonalloy_core::RenderedAudio {
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let mut definition = sample_only_definition(vec![sample_zone(
        "main",
        "../../testdata/assets/metal-hit.wav",
        0,
        127,
        1,
        127,
        None,
        0.0,
        0.08,
    )]);
    definition.performance = PerformanceDefinition::Monophonic {
        legato: true,
        portamento,
    };
    definition.layers[0].tuning_cents = tuning_cents;
    let GeneratorDefinition::Sample(sample) = &mut definition.layers[0].generator else {
        unreachable!();
    };
    sample.zones[0].pitch_tracking = pitch_tracking;
    definition.modulation = modulation_depth.map(|depth| ModulationDefinition {
        sources: vec![ModulationSourceDefinition::Lfo(LfoDefinition {
            id: "tuning_lfo".to_owned(),
            waveform: LfoWaveform::Sine,
            rate: sonalloy_schema::definition::ModulationRateDefinition {
                value: 2.0,
                unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
            },
            phase: 0.0,
            phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
        })],
        routes: vec![ModulationRouteDefinition {
            source: "tuning_lfo".to_owned(),
            target: format!("layer.{}.tuning", definition.layers[0].id),
            depth: ModulationDepthDefinition {
                value: depth,
                unit: sonalloy_schema::parameter::ModulationUnit::Cents,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
        },
    );
    let instrument = result
        .instrument
        .unwrap_or_else(|| panic!("compile diagnostics: {:?}", result.diagnostics));
    render_instrument(
        &instrument,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 257,
            duration_frames: 3_000,
            tail_frames: 0,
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
                absolute_frame: 1_024,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 72,
                    velocity: 100,
                },
            },
        ],
    )
    .expect("monophonic sample render succeeds")
}

#[test]
fn fixed_sample_ignores_monophonic_portamento_but_keeps_tuning_modulation() {
    let glide = Some(PortamentoDefinition { time_seconds: 0.1 });
    let fixed_with_portamento = render_monophonic_sample(false, glide, 35.0, Some(40.0));
    let fixed_without_portamento = render_monophonic_sample(false, None, 35.0, Some(40.0));
    assert_eq!(
        fixed_with_portamento.channels,
        fixed_without_portamento.channels
    );
    let fixed_without_tuning = render_monophonic_sample(false, None, 0.0, Some(40.0));
    assert_ne!(
        fixed_without_portamento.channels,
        fixed_without_tuning.channels
    );
    let fixed_without_modulation = render_monophonic_sample(false, None, 35.0, None);
    assert_ne!(
        fixed_without_portamento.channels,
        fixed_without_modulation.channels
    );

    let tracked_with_portamento = render_monophonic_sample(true, glide, 35.0, Some(40.0));
    let tracked_without_portamento = render_monophonic_sample(true, None, 35.0, Some(40.0));
    assert_ne!(
        tracked_with_portamento.channels,
        tracked_without_portamento.channels
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn sample_normalization_uses_each_zone_or_one_layer_reference() {
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let mut source = sample_only_definition(vec![
        sample_zone(
            "low",
            "../../testdata/assets/metal-hit.wav",
            0,
            60,
            1,
            127,
            None,
            0.0,
            0.08,
        ),
        sample_zone(
            "high",
            "../../testdata/assets/metal-hit.wav",
            61,
            127,
            1,
            127,
            None,
            0.08,
            0.16,
        ),
    ]);
    let GeneratorDefinition::Sample(sample) = &mut source.layers[0].generator else {
        unreachable!();
    };
    sample.zones[0].gain_db = 2.0;
    sample.zones[1].gain_db = -3.0;
    sample.normalize = Some(sonalloy_schema::definition::SampleNormalizationDefinition {
        scope: sonalloy_schema::definition::SampleNormalizationScope::Zone,
        measure: sonalloy_schema::definition::SampleNormalizationMeasure::Peak,
        target_db: -6.0,
        reference_zone: None,
    });
    let compile = |definition: &InstrumentDefinition| {
        compile_instrument(
            definition,
            &CompileContext {
                definition_base_dir: base_dir.clone(),
                process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
            },
        )
    };
    let zone_compiled = compile(&source)
        .instrument
        .expect("zone normalization compiles");
    let sonalloy_runtime::ir::CompiledGenerator::Sample(zone_sample) =
        &zone_compiled.layers[0].generator
    else {
        unreachable!();
    };
    for zone in &zone_sample.zones {
        let prepared = zone.source.as_ref().expect("sample zone is prepared");
        let peak = match &prepared.audio().channels {
            sonalloy_runtime::audio::PreparedAudioChannels::Mono { samples } => samples
                [zone.playback.start_frame..zone.playback.end_frame]
                .iter()
                .map(|value| value.abs())
                .fold(0.0_f32, f32::max),
            sonalloy_runtime::audio::PreparedAudioChannels::Stereo { left, right } => left
                [zone.playback.start_frame..zone.playback.end_frame]
                .iter()
                .chain(&right[zone.playback.start_frame..zone.playback.end_frame])
                .map(|value| value.abs())
                .fold(0.0_f32, f32::max),
        };
        let measured_db = 20.0 * peak.log10();
        assert_relative_eq!(zone.normalize_gain_db + measured_db, -6.0, epsilon = 1.0e-4);
        assert_relative_eq!(
            zone.effective_gain_db,
            zone.normalize_gain_db + zone.gain_db,
            epsilon = 1.0e-6
        );
    }
    assert_eq!(source.layers[0].gain_db, 0.0);

    let GeneratorDefinition::Sample(sample) = &mut source.layers[0].generator else {
        unreachable!();
    };
    sample.normalize = Some(sonalloy_schema::definition::SampleNormalizationDefinition {
        scope: sonalloy_schema::definition::SampleNormalizationScope::Layer,
        measure: sonalloy_schema::definition::SampleNormalizationMeasure::Peak,
        target_db: -6.0,
        reference_zone: Some("low".to_owned()),
    });
    let layer_compiled = compile(&source)
        .instrument
        .expect("layer normalization compiles");
    let sonalloy_runtime::ir::CompiledGenerator::Sample(layer_sample) =
        &layer_compiled.layers[0].generator
    else {
        unreachable!();
    };
    assert_eq!(
        layer_sample.zones[0].normalize_gain_db,
        layer_sample.zones[1].normalize_gain_db
    );
    assert_relative_eq!(
        layer_sample.zones[0].normalize_gain_db,
        zone_sample.zones[0].normalize_gain_db,
        epsilon = 1.0e-6
    );
}

#[test]
fn sample_normalization_rejects_silence_but_unconfigured_samples_still_compile() {
    let directory = tempfile::tempdir().expect("fixture directory creates");
    let path = directory.path().join("silent.wav");
    let mut bytes = Vec::with_capacity(52);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&44_u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&96_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&8_u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    std::fs::write(&path, bytes).expect("silent WAV writes");

    let mut source = sample_only_definition(vec![sample_zone(
        "silent",
        "silent.wav",
        0,
        127,
        1,
        127,
        None,
        0.0,
        0.08,
    )]);
    {
        let GeneratorDefinition::Sample(sample) = &mut source.layers[0].generator else {
            unreachable!();
        };
        sample.zones[0].asset.sha256 = None;
        sample.zones[0].playback.region.end_seconds = None;
    }
    let context = CompileContext {
        definition_base_dir: directory.path().to_path_buf(),
        process_spec: ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid spec"),
    };
    assert!(compile_instrument(&source, &context).instrument.is_some());

    let GeneratorDefinition::Sample(sample) = &mut source.layers[0].generator else {
        unreachable!();
    };
    sample.normalize = Some(sonalloy_schema::definition::SampleNormalizationDefinition {
        scope: sonalloy_schema::definition::SampleNormalizationScope::Zone,
        measure: sonalloy_schema::definition::SampleNormalizationMeasure::Peak,
        target_db: -6.0,
        reference_zone: None,
    });
    let result = compile_instrument(&source, &context);
    assert!(result.instrument.is_none());
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::CompileError
            && diagnostic.path.as_deref()
                == Some("layers[0].generator.sample.zones[0].playback.region")
    }));
}

#[test]
#[allow(clippy::too_many_lines)]
fn round_robin_selection_is_definition_ordered_and_block_independent() {
    let definition = sample_only_definition(vec![
        sample_zone(
            "hit_a",
            "../../testdata/assets/metal-hit.wav",
            60,
            60,
            1,
            127,
            Some("hits"),
            0.0,
            0.08,
        ),
        sample_zone(
            "hit_b",
            "../../testdata/assets/metal-hit.wav",
            60,
            60,
            1,
            127,
            Some("hits"),
            0.08,
            0.16,
        ),
    ]);
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let compiled_result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    let compiled = compiled_result.instrument.unwrap_or_else(|| {
        panic!(
            "round robin sample diagnostics: {:?}",
            compiled_result.diagnostics
        )
    });
    let sonalloy_runtime::ir::CompiledGenerator::Sample(sample) = &compiled.layers[0].generator
    else {
        panic!("sample layer compiles as a sample generator");
    };
    assert_eq!(sample.groups.len(), 1);
    assert_eq!(
        sample.groups[0].enabled_member_zone_indices.as_ref(),
        &[0, 1]
    );

    let events = [
        ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 2_000,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
        ScheduledEvent {
            absolute_frame: 4_000,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 6_000,
            kind: ProcessEventKind::NoteOff { note_id: 2 },
        },
        ScheduledEvent {
            absolute_frame: 8_000,
            kind: ProcessEventKind::NoteOn {
                note_id: 3,
                note_number: 60,
                velocity: 100,
            },
        },
    ];
    let render = |block_size| {
        render_instrument(
            &compiled,
            RenderRequest {
                sample_rate: 48_000.0,
                block_size,
                duration_frames: 8_512,
                tail_frames: 0,
            },
            &events,
        )
        .expect("round robin render succeeds")
    };
    let reference = render(32);
    let candidate = render(257);
    for (left, right) in reference.channels[0].iter().zip(&candidate.channels[0]) {
        assert_relative_eq!(*left, *right, epsilon = 1.0e-6);
    }
    let first = &reference.channels[0][0..128];
    let second = &reference.channels[0][4_000..4_128];
    let third = &reference.channels[0][8_000..8_128];
    assert!(
        first
            .iter()
            .zip(second)
            .map(|(left, right)| f64::from((*left - *right).abs()))
            .sum::<f64>()
            > 0.1
    );
    assert_relative_eq!(
        first.iter().map(|value| f64::from(*value)).sum::<f64>(),
        third.iter().map(|value| f64::from(*value)).sum::<f64>(),
        epsilon = 0.1
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn round_robin_selection_is_captured_before_voice_stealing() {
    let mut first_zone = sample_zone(
        "hit_a",
        "../../testdata/assets/metal-hit.wav",
        60,
        60,
        1,
        127,
        Some("hits"),
        0.44,
        0.45,
    );
    first_zone.gain_db = -60.0;
    let mut definition = sample_only_definition(vec![
        first_zone,
        sample_zone(
            "hit_b",
            "../../testdata/assets/metal-hit.wav",
            60,
            60,
            1,
            127,
            Some("hits"),
            0.08,
            0.16,
        ),
    ]);
    definition.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
        polyphony: 1,
        voice_stealing:
            sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
        choke_groups: Vec::new(),
        headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
    };
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let compiled = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir.clone(),
            process_spec: ProcessSpec::new(48_000.0, 32, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("pending selection fixture compiles");
    let stolen = render_instrument(
        &compiled,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 32,
            duration_frames: 1_024,
            tail_frames: 0,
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
                absolute_frame: 96,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 60,
                    velocity: 100,
                },
            },
            ScheduledEvent {
                absolute_frame: 800,
                kind: ProcessEventKind::NoteOff { note_id: 2 },
            },
        ],
    )
    .expect("voice stealing render succeeds");

    let mut direct = sample_only_definition(vec![sample_zone(
        "hit_b",
        "../../testdata/assets/metal-hit.wav",
        60,
        60,
        1,
        127,
        Some("hits"),
        0.08,
        0.16,
    )]);
    direct.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
        polyphony: 1,
        voice_stealing:
            sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
        choke_groups: Vec::new(),
        headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
    };
    let direct = compile_instrument(
        &direct,
        &CompileContext {
            definition_base_dir: base_dir.clone(),
            process_spec: ProcessSpec::new(48_000.0, 32, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("direct zone fixture compiles");
    let direct = render_instrument(
        &direct,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 32,
            duration_frames: 368,
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 3,
                note_number: 60,
                velocity: 100,
            },
        }],
    )
    .expect("direct zone render succeeds");
    let drain_frames = 240;
    for (stolen_sample, direct_sample) in stolen.channels[0]
        [96 + drain_frames..96 + drain_frames + 128]
        .iter()
        .zip(&direct.channels[0][drain_frames..drain_frames + 128])
    {
        assert_relative_eq!(*stolen_sample, *direct_sample, epsilon = 1.0e-6);
    }
    assert!(
        stolen.channels[0][96 + drain_frames..96 + drain_frames + 128]
            .iter()
            .any(|sample| sample.abs() > 0.01)
    );
    assert!(
        stolen.channels[0][96 + drain_frames..96 + drain_frames + 128]
            .iter()
            .any(|sample| sample.abs() > 0.01)
    );
}

#[test]
fn missing_required_round_robin_member_rejects_the_instrument() {
    let definition = sample_only_definition(vec![
        sample_zone(
            "missing",
            "../../testdata/assets/not-present.wav",
            60,
            60,
            1,
            127,
            Some("hits"),
            0.0,
            0.08,
        ),
        sample_zone(
            "valid",
            "../../testdata/assets/metal-hit.wav",
            60,
            60,
            1,
            127,
            Some("hits"),
            0.08,
            0.16,
        ),
    ]);
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == DiagnosticCode::AssetNotFound)
    );
    assert!(result.instrument.is_none());
}

#[test]
fn missing_required_sample_rejects_the_instrument() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/metallic-hybrid-missing-asset.json");
    let definition: InstrumentDefinition =
        serde_json::from_str(&std::fs::read_to_string(path).expect("missing fixture exists"))
            .expect("missing fixture parses");
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    assert!(result.instrument.is_none());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.code == DiagnosticCode::AssetNotFound })
    );
}

#[test]
fn sample_without_hash_is_enabled() {
    let mut definition = hybrid_definition();
    match &mut definition.layers[0].generator {
        sonalloy_schema::definition::GeneratorDefinition::Sample(sample) => {
            sample.zones[0].asset.sha256 = None;
        }
        sonalloy_schema::definition::GeneratorDefinition::Oscillator(_)
        | sonalloy_schema::definition::GeneratorDefinition::Noise(_)
        | sonalloy_schema::definition::GeneratorDefinition::PhysicalString(_)
        | sonalloy_schema::definition::GeneratorDefinition::Modal(_)
        | sonalloy_schema::definition::GeneratorDefinition::Additive(_)
        | sonalloy_schema::definition::GeneratorDefinition::Formant(_)
        | sonalloy_schema::definition::GeneratorDefinition::Granular(_)
        | sonalloy_schema::definition::GeneratorDefinition::WaveSequence(_)
        | sonalloy_schema::definition::GeneratorDefinition::Wavetable(_)
        | sonalloy_schema::definition::GeneratorDefinition::Spectral(_)
        | sonalloy_schema::definition::GeneratorDefinition::OperatorModulation(_) => {
            panic!("attack layer must be a sample")
        }
    }
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    let instrument = result.instrument.expect("sample without hash compiles");
    match &instrument.layers[0].generator {
        sonalloy_runtime::ir::CompiledGenerator::Sample(sample) => {
            assert!(sample.zones[0].is_enabled());
            assert!(sample.zones[0].source.is_some());
        }
        sonalloy_runtime::ir::CompiledGenerator::Oscillator(_)
        | sonalloy_runtime::ir::CompiledGenerator::Noise(_)
        | sonalloy_runtime::ir::CompiledGenerator::PhysicalString(_)
        | sonalloy_runtime::ir::CompiledGenerator::Modal(_)
        | sonalloy_runtime::ir::CompiledGenerator::Additive(_)
        | sonalloy_runtime::ir::CompiledGenerator::Formant(_)
        | sonalloy_runtime::ir::CompiledGenerator::Granular(_)
        | sonalloy_runtime::ir::CompiledGenerator::WaveSequence(_)
        | sonalloy_runtime::ir::CompiledGenerator::Wavetable(_)
        | sonalloy_runtime::ir::CompiledGenerator::Spectral(_)
        | sonalloy_runtime::ir::CompiledGenerator::OperatorModulation(_) => {
            panic!("attack layer must be a sample")
        }
    }
}

#[test]
fn absolute_sample_path_is_enabled() {
    let mut definition = hybrid_definition();
    let asset_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/assets/metal-hit.wav")
        .canonicalize()
        .expect("reference asset exists");
    match &mut definition.layers[0].generator {
        sonalloy_schema::definition::GeneratorDefinition::Sample(sample) => {
            sample.zones[0].asset.path = asset_path.to_string_lossy().into_owned();
        }
        sonalloy_schema::definition::GeneratorDefinition::Oscillator(_)
        | sonalloy_schema::definition::GeneratorDefinition::Noise(_)
        | sonalloy_schema::definition::GeneratorDefinition::PhysicalString(_)
        | sonalloy_schema::definition::GeneratorDefinition::Modal(_)
        | sonalloy_schema::definition::GeneratorDefinition::Additive(_)
        | sonalloy_schema::definition::GeneratorDefinition::Formant(_)
        | sonalloy_schema::definition::GeneratorDefinition::Granular(_)
        | sonalloy_schema::definition::GeneratorDefinition::WaveSequence(_)
        | sonalloy_schema::definition::GeneratorDefinition::Wavetable(_)
        | sonalloy_schema::definition::GeneratorDefinition::Spectral(_)
        | sonalloy_schema::definition::GeneratorDefinition::OperatorModulation(_) => {
            panic!("attack layer must be a sample")
        }
    }
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
        },
    );
    assert!(result.instrument.is_some());
}

#[test]
fn mismatched_sample_hash_rejects_the_instrument() {
    let mut definition = hybrid_definition();
    match &mut definition.layers[0].generator {
        sonalloy_schema::definition::GeneratorDefinition::Sample(sample) => {
            sample.zones[0].asset.sha256 = Some("00".repeat(32));
        }
        sonalloy_schema::definition::GeneratorDefinition::Oscillator(_)
        | sonalloy_schema::definition::GeneratorDefinition::Noise(_)
        | sonalloy_schema::definition::GeneratorDefinition::PhysicalString(_)
        | sonalloy_schema::definition::GeneratorDefinition::Modal(_)
        | sonalloy_schema::definition::GeneratorDefinition::Additive(_)
        | sonalloy_schema::definition::GeneratorDefinition::Formant(_)
        | sonalloy_schema::definition::GeneratorDefinition::Granular(_)
        | sonalloy_schema::definition::GeneratorDefinition::WaveSequence(_)
        | sonalloy_schema::definition::GeneratorDefinition::Wavetable(_)
        | sonalloy_schema::definition::GeneratorDefinition::Spectral(_)
        | sonalloy_schema::definition::GeneratorDefinition::OperatorModulation(_) => {
            panic!("attack layer must be a sample")
        }
    }
    let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/instruments");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: base_dir,
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    assert!(result.instrument.is_none());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == DiagnosticCode::AssetHashMismatch)
    );
}
