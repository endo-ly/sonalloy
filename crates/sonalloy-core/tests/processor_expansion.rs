use std::path::PathBuf;
use std::sync::Arc;

use sonalloy_core::{CompileContext, RenderRequest, compile_instrument, render_instrument};
use sonalloy_runtime::process::{
    InstrumentProcessor, ProcessBlock, ProcessContext, ProcessEventKind, ProcessSpec,
    ScheduledEvent,
};
use sonalloy_schema::definition::{
    AdsrDefinition, BitcrusherProcessorDefinition, ChorusProcessorDefinition,
    CompressorProcessorDefinition, DynamicsDetectorDefinition, EqProcessorDefinition,
    FilterModeDefinition, FlangerProcessorDefinition, GateProcessorDefinition, GeneratorDefinition,
    InstrumentDefinition, LimiterProcessorDefinition, ModulationCurve, ModulationDefinition,
    ModulationDepthDefinition, ModulationRouteDefinition, OscillatorWaveform,
    PhaserProcessorDefinition, ProcessorDefinition, ResonatorProcessorDefinition,
};

fn base_definition() -> InstrumentDefinition {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/basic-poly-synth.json");
    let mut definition: InstrumentDefinition =
        serde_json::from_str(&std::fs::read_to_string(path).expect("reference Definition exists"))
            .expect("reference Definition parses");
    definition.layers[0].gain_db = 0.0;
    definition.layers[0].envelope = AdsrDefinition {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain_level: 1.0,
        release_seconds: 0.05,
        attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
        decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
        decay_depth_db: 60.0,
        declick: true,
    };
    definition.layers[0].processors.clear();
    definition.voice_processors.clear();
    definition.global_processors.clear();
    definition.modulation = None;
    definition
}

fn compile(
    definition: &InstrumentDefinition,
    sample_rate: f64,
    block_size: usize,
) -> Arc<sonalloy_runtime::ir::CompiledInstrument> {
    let result = compile_instrument(
        definition,
        &CompileContext {
            definition_base_dir: PathBuf::from("."),
            process_spec: ProcessSpec::new(sample_rate, block_size, 0, 2).expect("valid spec"),
        },
    );
    assert!(
        result
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity
                != sonalloy_schema::diagnostics::DiagnosticSeverity::Error),
        "processor definition must compile: {:?}",
        result.diagnostics
    );
    result.instrument.expect("processor definition compiles")
}

fn render(
    definition: &InstrumentDefinition,
    sample_rate: f64,
    block_size: usize,
    frames: u64,
) -> sonalloy_core::RenderedAudio {
    render_instrument(
        &compile(definition, sample_rate, block_size),
        RenderRequest {
            sample_rate,
            block_size,
            duration_frames: frames,
            tail_frames: 0,
        },
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 120,
                velocity: 110,
            },
        }],
    )
    .expect("processor render succeeds")
}

fn render_events(
    definition: &InstrumentDefinition,
    sample_rate: f64,
    block_size: usize,
    frames: u64,
    events: &[ScheduledEvent],
) -> sonalloy_core::RenderedAudio {
    render_instrument(
        &compile(definition, sample_rate, block_size),
        RenderRequest {
            sample_rate,
            block_size,
            duration_frames: frames,
            tail_frames: 0,
        },
        events,
    )
    .expect("processor event render succeeds")
}

fn note_on() -> ScheduledEvent {
    ScheduledEvent {
        absolute_frame: 0,
        kind: ProcessEventKind::NoteOn {
            note_id: 1,
            note_number: 120,
            velocity: 110,
        },
    }
}

#[test]
fn chorus_delay_boundaries_remain_valid_during_long_renders() {
    let mut definition = base_definition();
    definition.global_processors = vec![ProcessorDefinition::Chorus(ChorusProcessorDefinition {
        id: "chorus".to_owned(),
        delay_ms: 15.0,
        rate_hz: 0.35,
        depth: 0.65,
        feedback: 0.1,
        width: 0.8,
        mix: 0.3,
    })];
    let duration_frames = 60 * 48_000;
    for block_size in [64, 257, 1_024] {
        let audio = render(&definition, 48_000.0, block_size, duration_frames);
        assert_eq!(
            audio.frames(),
            usize::try_from(duration_frames).expect("duration fits in memory")
        );
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
    }

    let short_257 = render(&definition, 48_000.0, 257, 4_800);
    let short_1_024 = render(&definition, 48_000.0, 1_024, 4_800);
    for (left, right) in short_257.channels.iter().zip(&short_1_024.channels) {
        assert!(
            left.iter()
                .zip(right)
                .all(|(left, right)| (left - right).abs() < 1.0e-6),
            "short chorus render changed across block sizes"
        );
    }
}

#[test]
fn filter_mode_defaults_to_low_pass_when_omitted() {
    let processor: ProcessorDefinition = serde_json::from_value(serde_json::json!({
        "type": "filter",
        "id": "tone",
        "cutoff_hz": 1_000.0,
        "resonance": 0.2,
    }))
    .expect("filter without mode parses");
    assert!(matches!(
        processor,
        ProcessorDefinition::Filter(value) if value.mode == FilterModeDefinition::LowPass
    ));
}

#[test]
fn filter_modes_are_serialized_and_produce_distinct_outputs() {
    let mut definition = base_definition();
    let mut outputs = Vec::new();
    for mode in [
        FilterModeDefinition::LowPass,
        FilterModeDefinition::HighPass,
        FilterModeDefinition::BandPass,
        FilterModeDefinition::Notch,
    ] {
        definition.voice_processors = vec![ProcessorDefinition::Filter(
            sonalloy_schema::definition::FilterProcessorDefinition {
                id: "tone".to_owned(),
                mode,
                cutoff_hz: 1_000.0,
                resonance: 0.4,
            },
        )];
        let json = serde_json::to_value(&definition).expect("definition serializes");
        assert_eq!(
            json["voice_processors"][0]["mode"],
            serde_json::to_value(mode).unwrap()
        );
        outputs.push(render(&definition, 48_000.0, 64, 2_048).channels[0].clone());
    }
    assert!(outputs.iter().flatten().all(|sample| sample.is_finite()));
    assert!(
        outputs[0]
            .iter()
            .zip(&outputs[1])
            .any(|(left, right)| (left - right).abs() > 1.0e-4)
    );
    assert!(
        outputs[2]
            .iter()
            .zip(&outputs[3])
            .any(|(left, right)| (left - right).abs() > 1.0e-4)
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn all_processor_scopes_compile_with_stable_parameter_ids() {
    let mut definition = base_definition();
    definition.layers[0].processors = vec![
        ProcessorDefinition::Eq(EqProcessorDefinition {
            id: "layer_eq".to_owned(),
            low_frequency_hz: 120.0,
            low_gain_db: 2.0,
            mid_frequency_hz: 1_000.0,
            mid_gain_db: -2.0,
            mid_q: 1.0,
            high_frequency_hz: 8_000.0,
            high_gain_db: 1.0,
            low_q: 1.2,
            high_q: 0.8,
            high_pass_hz: Some(60.0),
            high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::Db24,
            low_pass_hz: Some(15_000.0),
            low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::Db12,
        }),
        ProcessorDefinition::Resonator(ResonatorProcessorDefinition {
            id: "body".to_owned(),
            frequency_hz: 220.0,
            decay_seconds: 0.4,
            damping: 0.3,
            mix: 0.2,
        }),
        ProcessorDefinition::Bitcrusher(BitcrusherProcessorDefinition {
            id: "crush".to_owned(),
            bit_depth: 8.0,
            sample_rate_ratio: 0.5,
            mix: 0.2,
            dither: true,
            post_filter_hz: None,
        }),
    ];
    definition.voice_processors = vec![
        ProcessorDefinition::Eq(EqProcessorDefinition {
            id: "voice_eq".to_owned(),
            low_frequency_hz: 120.0,
            low_gain_db: 0.0,
            mid_frequency_hz: 1_000.0,
            mid_gain_db: 0.0,
            mid_q: 1.0,
            high_frequency_hz: 8_000.0,
            high_gain_db: 0.0,
            low_q: std::f32::consts::FRAC_1_SQRT_2,
            high_q: std::f32::consts::FRAC_1_SQRT_2,
            high_pass_hz: None,
            high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
            low_pass_hz: None,
            low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
        }),
        ProcessorDefinition::Resonator(ResonatorProcessorDefinition {
            id: "voice_body".to_owned(),
            frequency_hz: 440.0,
            decay_seconds: 0.2,
            damping: 0.5,
            mix: 0.1,
        }),
        ProcessorDefinition::Compressor(CompressorProcessorDefinition {
            id: "glue".to_owned(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 15.0,
            release_ms: 180.0,
            knee_db: 6.0,
            makeup_gain_db: 2.0,
            mix: 1.0,
            detector: sonalloy_schema::definition::DynamicsDetectorDefinition::SelfSignal,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
            rms_window_ms: 10.0,
            sidechain_hpf_hz: 0.0,
            stereo_link: 1.0,
            auto_release: true,
        }),
        ProcessorDefinition::Limiter(LimiterProcessorDefinition {
            id: "voice_ceiling".to_owned(),
            ceiling_db: -1.0,
            release_ms: 80.0,
            input_gain_db: 0.0,
            lookahead_ms: 2.5,
            true_peak: true,
            hold_ms: 2.0,
        }),
    ];
    definition.global_processors = vec![
        ProcessorDefinition::Eq(EqProcessorDefinition {
            id: "global_eq".to_owned(),
            low_frequency_hz: 120.0,
            low_gain_db: 0.0,
            mid_frequency_hz: 1_000.0,
            mid_gain_db: 0.0,
            mid_q: 1.0,
            high_frequency_hz: 8_000.0,
            high_gain_db: 0.0,
            low_q: std::f32::consts::FRAC_1_SQRT_2,
            high_q: std::f32::consts::FRAC_1_SQRT_2,
            high_pass_hz: None,
            high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
            low_pass_hz: None,
            low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
        }),
        ProcessorDefinition::Chorus(ChorusProcessorDefinition {
            id: "chorus".to_owned(),
            delay_ms: 15.0,
            rate_hz: 0.35,
            depth: 0.65,
            feedback: 0.1,
            width: 0.8,
            mix: 0.3,
        }),
        ProcessorDefinition::Flanger(FlangerProcessorDefinition {
            id: "flanger".to_owned(),
            delay_ms: 2.0,
            rate_hz: 0.25,
            depth: 0.8,
            feedback: 0.55,
            width: 0.5,
            through_zero: false,
            mix: 0.2,
        }),
        ProcessorDefinition::Phaser(PhaserProcessorDefinition {
            id: "phaser".to_owned(),
            stages: 6,
            center_hz: 900.0,
            sweep_octaves: 3.0,
            rate_hz: 0.3,
            depth: 0.8,
            feedback: 0.4,
            width: 0.7,
            mix: 0.2,
        }),
        ProcessorDefinition::Compressor(CompressorProcessorDefinition {
            id: "master_glue".to_owned(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 15.0,
            release_ms: 180.0,
            knee_db: 6.0,
            makeup_gain_db: 2.0,
            mix: 1.0,
            detector: sonalloy_schema::definition::DynamicsDetectorDefinition::SelfSignal,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
            rms_window_ms: 10.0,
            sidechain_hpf_hz: 0.0,
            stereo_link: 1.0,
            auto_release: true,
        }),
        ProcessorDefinition::Limiter(LimiterProcessorDefinition {
            id: "ceiling".to_owned(),
            ceiling_db: -1.0,
            release_ms: 80.0,
            input_gain_db: 0.0,
            lookahead_ms: 2.5,
            true_peak: true,
            hold_ms: 2.0,
        }),
    ];
    let compiled = compile(&definition, 48_000.0, 257);
    let ids: Vec<_> = compiled
        .parameters()
        .iter()
        .map(|parameter| parameter.id.as_str())
        .collect();
    for id in [
        "layer.body.processor.layer_eq.low_gain_db",
        "layer.body.processor.layer_eq.low_q",
        "layer.body.processor.layer_eq.high_q",
        "layer.body.processor.body.frequency_hz",
        "layer.body.processor.crush.bit_depth",
        "voice.processor.voice_eq.mid_gain_db",
        "voice.processor.voice_body.decay_seconds",
        "voice.processor.glue.threshold_db",
        "voice.processor.voice_ceiling.ceiling_db",
        "global.processor.global_eq.high_gain_db",
        "global.processor.chorus.rate_hz",
        "global.processor.flanger.feedback",
        "global.processor.phaser.mix",
        "global.processor.master_glue.makeup_gain_db",
        "global.processor.ceiling.input_gain_db",
    ] {
        assert!(ids.contains(&id), "missing parameter {id}");
    }
    for static_field in [
        "low_frequency_hz",
        "mid_frequency_hz",
        "mid_q",
        "high_frequency_hz",
        "delay_ms",
        "stages",
        "center_hz",
        "sweep_octaves",
        "attack_ms",
        "release_ms",
        "knee_db",
    ] {
        assert!(
            !ids.iter().any(|id| id.ends_with(static_field)),
            "static field registered as a parameter: {static_field}"
        );
    }
    assert_eq!(
        compiled.layers[0]
            .processors
            .iter()
            .map(|processor| processor.id.as_str())
            .collect::<Vec<_>>(),
        ["layer_eq", "body", "crush"]
    );
    assert_eq!(
        compiled
            .voice_processors
            .iter()
            .map(|processor| processor.id.as_str())
            .collect::<Vec<_>>(),
        ["voice_eq", "voice_body", "glue", "voice_ceiling"]
    );
    assert_eq!(
        compiled
            .global_processors
            .iter()
            .map(|processor| processor.id.as_str())
            .collect::<Vec<_>>(),
        [
            "global_eq",
            "chorus",
            "flanger",
            "phaser",
            "master_glue",
            "ceiling"
        ]
    );
    let audio = render(&definition, 48_000.0, 257, 2_048);
    assert!(
        audio
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn processor_parameter_changes_and_global_modulation_are_block_size_independent() {
    let mut definition = base_definition();
    definition.layers[0].processors = vec![ProcessorDefinition::Resonator(
        ResonatorProcessorDefinition {
            id: "body".to_owned(),
            frequency_hz: 220.0,
            decay_seconds: 0.55,
            damping: 0.35,
            mix: 0.7,
        },
    )];
    definition.voice_processors = vec![ProcessorDefinition::Compressor(
        CompressorProcessorDefinition {
            id: "glue".to_owned(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 15.0,
            release_ms: 180.0,
            knee_db: 6.0,
            makeup_gain_db: 0.0,
            mix: 1.0,
            detector: sonalloy_schema::definition::DynamicsDetectorDefinition::SelfSignal,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
            rms_window_ms: 10.0,
            sidechain_hpf_hz: 0.0,
            stereo_link: 1.0,
            auto_release: true,
        },
    )];
    definition.global_processors = vec![ProcessorDefinition::Chorus(ChorusProcessorDefinition {
        id: "chorus".to_owned(),
        delay_ms: 15.0,
        rate_hz: 0.35,
        depth: 0.0,
        feedback: 0.1,
        width: 0.0,
        mix: 0.6,
    })];
    definition.modulation = Some(ModulationDefinition {
        sources: Vec::new(),
        routes: vec![ModulationRouteDefinition {
            source: "mod_wheel".to_owned(),
            target: "global.processor.chorus.width".to_owned(),
            depth: ModulationDepthDefinition {
                value: 1.0,
                unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });

    let compiled = compile(&definition, 48_000.0, 257);
    let frequency = compiled
        .parameter_handle("layer.body.processor.body.frequency_hz")
        .expect("layer resonator frequency parameter");
    let threshold = compiled
        .parameter_handle("voice.processor.glue.threshold_db")
        .expect("voice compressor threshold parameter");
    let depth = compiled
        .parameter_handle("global.processor.chorus.depth")
        .expect("global chorus depth parameter");
    let events = [
        note_on(),
        ScheduledEvent {
            absolute_frame: 512,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: compiled.parameter_catalog_revision(),
                parameter: frequency,
                normalized: 1.0,
            },
        },
        ScheduledEvent {
            absolute_frame: 1_024,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: compiled.parameter_catalog_revision(),
                parameter: threshold,
                normalized: 0.0,
            },
        },
        ScheduledEvent {
            absolute_frame: 1_536,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: compiled.parameter_catalog_revision(),
                parameter: depth,
                normalized: 1.0,
            },
        },
        ScheduledEvent {
            absolute_frame: 2_048,
            kind: ProcessEventKind::ModWheel { value: 1.0 },
        },
    ];
    let baseline = render_events(&definition, 48_000.0, 257, 4_096, &[note_on()]);
    let renders = [32, 64, 257, 1_024]
        .map(|block_size| render_events(&definition, 48_000.0, block_size, 4_096, &events));
    for audio in &renders {
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
    }
    assert!(
        baseline.channels[0]
            .iter()
            .zip(&renders[0].channels[0])
            .skip(2_500)
            .any(|(before, after)| (before - after).abs() > 1.0e-4)
    );

    let reference = &renders[0];
    for (block_size, audio) in [32, 64, 257, 1_024].into_iter().zip(&renders) {
        let (max_error, squared_error) = reference.channels[0].iter().zip(&audio.channels[0]).fold(
            (0.0_f32, 0.0_f32),
            |(max_error, squared_error), (left, right)| {
                let error = (left - right).abs();
                (max_error.max(error), squared_error + error * error)
            },
        );
        #[allow(clippy::cast_precision_loss)]
        let error_rms = (squared_error / reference.channels[0].len() as f32).sqrt();
        assert!(
            max_error <= 1.0e-2 && error_rms <= 2.0e-3,
            "block size {block_size} differs by max {max_error} and RMS {error_rms}"
        );
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn processor_expansion_reset_matches_a_fresh_runtime() {
    let mut definition = base_definition();
    definition.layers[0].processors = vec![
        ProcessorDefinition::Resonator(ResonatorProcessorDefinition {
            id: "ring".to_owned(),
            frequency_hz: 330.0,
            decay_seconds: 0.4,
            damping: 0.35,
            mix: 0.35,
        }),
        ProcessorDefinition::Bitcrusher(BitcrusherProcessorDefinition {
            id: "crush".to_owned(),
            bit_depth: 8.0,
            sample_rate_ratio: 0.5,
            mix: 0.2,
            dither: true,
            post_filter_hz: None,
        }),
    ];
    definition.voice_processors = vec![ProcessorDefinition::Eq(EqProcessorDefinition {
        id: "voice_eq".to_owned(),
        low_frequency_hz: 120.0,
        low_gain_db: 1.0,
        mid_frequency_hz: 1_000.0,
        mid_gain_db: -2.0,
        mid_q: 1.0,
        high_frequency_hz: 8_000.0,
        high_gain_db: 2.0,
        low_q: std::f32::consts::FRAC_1_SQRT_2,
        high_q: std::f32::consts::FRAC_1_SQRT_2,
        high_pass_hz: None,
        high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
        low_pass_hz: None,
        low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
    })];
    definition.global_processors = vec![
        ProcessorDefinition::Chorus(ChorusProcessorDefinition {
            id: "chorus".to_owned(),
            delay_ms: 15.0,
            rate_hz: 0.35,
            depth: 0.65,
            feedback: 0.1,
            width: 0.8,
            mix: 0.3,
        }),
        ProcessorDefinition::Flanger(FlangerProcessorDefinition {
            id: "flanger".to_owned(),
            delay_ms: 2.0,
            rate_hz: 0.25,
            depth: 0.8,
            feedback: 0.55,
            width: 0.5,
            through_zero: false,
            mix: 0.2,
        }),
        ProcessorDefinition::Phaser(PhaserProcessorDefinition {
            id: "phaser".to_owned(),
            stages: 6,
            center_hz: 900.0,
            sweep_octaves: 3.0,
            rate_hz: 0.3,
            depth: 0.8,
            feedback: 0.4,
            width: 0.7,
            mix: 0.2,
        }),
        ProcessorDefinition::Compressor(CompressorProcessorDefinition {
            id: "compressor".to_owned(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 15.0,
            release_ms: 180.0,
            knee_db: 6.0,
            makeup_gain_db: 2.0,
            mix: 1.0,
            detector: sonalloy_schema::definition::DynamicsDetectorDefinition::SelfSignal,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
            rms_window_ms: 10.0,
            sidechain_hpf_hz: 0.0,
            stereo_link: 1.0,
            auto_release: true,
        }),
        ProcessorDefinition::Limiter(LimiterProcessorDefinition {
            id: "limiter".to_owned(),
            ceiling_db: -1.0,
            release_ms: 80.0,
            input_gain_db: 0.0,
            lookahead_ms: 2.5,
            true_peak: true,
            hold_ms: 2.0,
        }),
    ];
    let compiled = compile(&definition, 48_000.0, 257);
    let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
    let event = [sonalloy_runtime::process::ProcessEvent {
        sample_offset: 0,
        kind: ProcessEventKind::NoteOn {
            note_id: 1,
            note_number: 120,
            velocity: 110,
        },
    }];
    let mut runtime = compiled.instantiate();
    runtime.prepare(spec).expect("runtime prepares");
    runtime.activate().expect("runtime activates");
    let mut first_left = vec![0.0; 257];
    let mut first_right = vec![0.0; 257];
    let mut first_output: [&mut [f32]; 2] = [&mut first_left, &mut first_right];
    runtime
        .process(ProcessBlock {
            frames: 257,
            context: ProcessContext {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events: &event,
            input: &[],
            output: &mut first_output,
        })
        .expect("first process");
    runtime.reset().expect("runtime resets");
    let mut reset_left = vec![0.0; 257];
    let mut reset_right = vec![0.0; 257];
    let mut reset_output: [&mut [f32]; 2] = [&mut reset_left, &mut reset_right];
    runtime
        .process(ProcessBlock {
            frames: 257,
            context: ProcessContext {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events: &event,
            input: &[],
            output: &mut reset_output,
        })
        .expect("reset process");
    assert_eq!(first_left, reset_left);
    assert_eq!(first_right, reset_right);
}

#[test]
fn limiter_never_exceeds_its_ceiling() {
    let mut definition = base_definition();
    let GeneratorDefinition::Oscillator(oscillator) = &mut definition.layers[0].generator else {
        panic!("reference generator must be an oscillator");
    };
    oscillator.waveform = OscillatorWaveform::Sine;
    definition.global_processors = vec![ProcessorDefinition::Limiter(LimiterProcessorDefinition {
        id: "ceiling".to_owned(),
        ceiling_db: -6.0,
        release_ms: 80.0,
        input_gain_db: 10.0,
        lookahead_ms: 2.5,
        true_peak: true,
        hold_ms: 2.0,
    })];
    let audio = render_events(
        &definition,
        48_000.0,
        32,
        4_096,
        &[ScheduledEvent {
            absolute_frame: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 120,
                velocity: 110,
            },
        }],
    );
    let peak = audio
        .channels
        .iter()
        .flatten()
        .map(|sample| sample.abs())
        .fold(0.0_f32, f32::max);
    let late_peak = audio.channels[0][2048..]
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    let ceiling = 10.0_f32.powf(-6.0 / 20.0);
    assert!(peak <= ceiling + 6.0e-5, "peak={peak}");
    assert!(late_peak <= ceiling + 1.0e-5, "late={late_peak}");
}

#[test]
fn nonlinear_processor_attributes_flow_through_compilation() {
    use sonalloy_schema::definition::{
        DriveProcessorDefinition, DriveTopologyDefinition, LadderFilterProcessorDefinition,
        OversamplingModeDefinition,
    };

    let mut definition = base_definition();
    definition.layers[0].processors = vec![
        ProcessorDefinition::LadderFilter(LadderFilterProcessorDefinition {
            id: "ladder".to_owned(),
            cutoff_hz: 2_500.0,
            resonance: 0.4,
            drive: 0.2,
            passband_compensation: 0.8,
            oversampling: OversamplingModeDefinition::X4,
        }),
        ProcessorDefinition::Drive(DriveProcessorDefinition {
            id: "drive".to_owned(),
            amount: 0.6,
            mix: 1.0,
            topology: DriveTopologyDefinition::Tube,
            oversampling: OversamplingModeDefinition::X2,
            pre_high_pass_hz: 40.0,
            post_low_pass_hz: 16_000.0,
        }),
        ProcessorDefinition::Bitcrusher(BitcrusherProcessorDefinition {
            id: "crush".to_owned(),
            bit_depth: 1.0,
            sample_rate_ratio: 1.0,
            mix: 1.0,
            dither: false,
            post_filter_hz: Some(8_000.0),
        }),
    ];
    let compiled = compile(&definition, 48_000.0, 64);
    let audio = render(&definition, 48_000.0, 64, 4_096);
    assert!(
        audio
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert!(
        audio.channels[0].iter().any(|sample| sample.abs() > 1.0e-3),
        "processor chain produced silence"
    );
    assert!(
        compiled
            .parameter_handle("layer.body.processor.ladder.cutoff")
            .is_some()
    );

    for block_size in [32, 256] {
        let block_audio = render(&definition, 48_000.0, block_size, 4_096);
        for (reference, candidate) in audio.channels[0].iter().zip(&block_audio.channels[0]) {
            assert!((reference - candidate).abs() < 1.0e-5);
        }
    }
}

#[test]
fn limiter_reports_lookahead_and_true_peak_latency() {
    let latency = |true_peak: bool| {
        let mut definition = base_definition();
        definition.global_processors =
            vec![ProcessorDefinition::Limiter(LimiterProcessorDefinition {
                id: "ceiling".to_owned(),
                ceiling_db: -1.0,
                release_ms: 80.0,
                input_gain_db: 0.0,
                lookahead_ms: 2.5,
                true_peak,
                hold_ms: 2.0,
            })];
        compile(&definition, 48_000.0, 64).reported_latency_frames
    };

    assert_eq!(latency(true), 126);
    assert_eq!(latency(false), 120);
}

#[test]
fn voice_gate_lookahead_reports_latency_and_drains_the_note_tail() {
    let mut baseline_definition = base_definition();
    baseline_definition.layers[0].envelope.release_curve =
        sonalloy_schema::definition::AdsrCurve::Linear;
    let mut gated_definition = base_definition();
    gated_definition.layers[0].envelope.release_curve =
        sonalloy_schema::definition::AdsrCurve::Linear;
    gated_definition.voice_processors = vec![ProcessorDefinition::Gate(GateProcessorDefinition {
        id: "voice_gate".to_owned(),
        threshold_db: -80.0,
        hysteresis_db: 0.0,
        attack_ms: 0.1,
        hold_ms: 0.0,
        release_ms: 5.0,
        range_db: 0.0,
        detector: DynamicsDetectorDefinition::SelfSignal,
        lookahead_ms: 2.0,
    })];
    let latency = 96_usize;
    assert_eq!(
        compile(&gated_definition, 48_000.0, 257).reported_latency_frames,
        latency
    );

    let note_off_frame = 1_024_usize;
    let release_frames = 2_400_usize;
    let release_end = note_off_frame + release_frames;
    let frames = 4_096_u64;
    let events = [
        note_on(),
        ScheduledEvent {
            absolute_frame: note_off_frame as u64,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
    ];
    let baseline = render_events(&baseline_definition, 48_000.0, 257, frames, &events);
    let gated = render_events(&gated_definition, 48_000.0, 257, frames, &events);

    let peak = |samples: &[f32]| {
        samples
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    };
    let released_tail = peak(&baseline.channels[0][release_end - latency..release_end]);
    let drained_tail = peak(&gated.channels[0][release_end..release_end + latency]);
    assert!(released_tail > 1.0e-3);
    assert!(
        (drained_tail - released_tail).abs() < 1.0e-6,
        "tail {drained_tail} source {released_tail}"
    );

    for (index, sample) in gated.channels[0].iter().enumerate().skip(latency) {
        let expected = baseline.channels[0][index - latency];
        assert!(
            (sample - expected).abs() < 1.0e-7,
            "gated output diverged at {index}"
        );
    }
}
