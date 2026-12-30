use sonalloy_core::compiler::{CompileContext, compile_instrument};
use sonalloy_runtime::process::ProcessSpec;
use sonalloy_schema::definition::{FlangerProcessorDefinition, ProcessorDefinition};

mod support {
    use sonalloy_schema::definition::{
        AdsrDefinition, CURRENT_SCHEMA_VERSION, GeneratorDefinition, InstrumentDefinition,
        InstrumentMetadata, LayerDefinition, LayerTriggerDefinition, LayerTriggerEvent,
        OscillatorDefinition, OscillatorWaveform, PerformanceDefinition, VoiceStealingDefinition,
    };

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
}

#[test]
fn through_zero_reports_its_dry_delay_as_latency() {
    for (through_zero, expected) in [(false, 0_usize), (true, 96)] {
        let mut source = crate::support::definition();
        source
            .global_processors
            .push(ProcessorDefinition::Flanger(FlangerProcessorDefinition {
                id: "flange".to_owned(),
                delay_ms: 2.0,
                rate_hz: 0.2,
                depth: 0.5,
                feedback: 0.0,
                width: 0.5,
                through_zero,
                mix: 0.5,
            }));
        let compiled = compile_instrument(
            &source,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
            },
        )
        .instrument
        .expect("flanger compiles");
        assert_eq!(
            compiled.global_processors[0]
                .processor
                .intrinsic_latency_frames(),
            expected
        );
    }
}
