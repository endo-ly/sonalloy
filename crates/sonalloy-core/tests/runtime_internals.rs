mod allocator {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCATION_COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    struct CountingAllocator;

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc(layout) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc_zeroed(layout) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) };
        }

        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let pointer = unsafe { System.realloc(pointer, layout, new_size) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }
    }

    fn record_allocation() {
        ALLOCATION_COUNT.with(|count| {
            if let Some(value) = count.get() {
                count.set(Some(value.saturating_add(1)));
            }
        });
    }

    pub(crate) fn count_allocations(function: impl FnOnce()) -> usize {
        let previous = ALLOCATION_COUNT.with(|count| count.replace(Some(0)));
        assert!(
            previous.is_none(),
            "allocation measurement cannot be nested"
        );
        function();
        ALLOCATION_COUNT.with(|count| {
            count
                .replace(None)
                .expect("allocation measurement was unexpectedly disabled")
        })
    }
}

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

mod instrument_tests {
    use approx::assert_relative_eq;

    use std::sync::Arc;

    use crate::support::definition;
    use sonalloy_core::compiler::{CompileContext, compile_instrument};
    use sonalloy_runtime::ir::CompiledInstrument;
    use sonalloy_runtime::process::{
        InstrumentProcessor, ProcessBlock, ProcessContext, ProcessError, ProcessEvent,
        ProcessEventKind, ProcessSpec,
    };
    use sonalloy_runtime::test_internal::ExternalAudioBlock;
    use sonalloy_runtime::test_internal::ProcessorTargetSpan;
    use sonalloy_runtime::test_internal::RuntimeGeneration as InstrumentRuntime;
    use sonalloy_runtime::test_internal::{QUANTUM_FRAMES, SUB_QUANTUM_FRAMES};

    pub(crate) fn compiled(polyphony: u16) -> Arc<CompiledInstrument> {
        let mut definition = definition();
        definition.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        compile_instrument(
            &definition,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid spec"),
            },
        )
        .instrument
        .expect("definition compiles")
    }

    pub(crate) fn runtime_with(
        definition: &sonalloy_schema::definition::InstrumentDefinition,
    ) -> InstrumentRuntime {
        let result = compile_instrument(
            definition,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
            },
        );
        InstrumentRuntime::new(result.instrument.expect("compiled"))
    }

    pub(crate) fn external_runtime_with(
        definition: &sonalloy_schema::definition::InstrumentDefinition,
    ) -> InstrumentRuntime {
        let result = compile_instrument(
            definition,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, 64, 2, 2).expect("valid spec"),
            },
        );
        InstrumentRuntime::new(result.instrument.expect("compiled"))
    }

    pub(crate) fn runtime() -> InstrumentRuntime {
        runtime_with(&definition())
    }

    pub(crate) fn monophonic_definition(
        legato: bool,
        portamento_seconds: Option<f32>,
    ) -> sonalloy_schema::definition::InstrumentDefinition {
        let mut value = definition();
        value.performance = sonalloy_schema::definition::PerformanceDefinition::Monophonic {
            legato,
            portamento: portamento_seconds.map(|time_seconds| {
                sonalloy_schema::definition::PortamentoDefinition { time_seconds }
            }),
        };
        value
    }

    pub(crate) fn prepare(runtime: &mut InstrumentRuntime) {
        runtime
            .prepare(ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"))
            .expect("prepare");
    }

    pub(crate) fn process(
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
                context: sonalloy_runtime::process::ProcessContext {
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
            .expect("process succeeds");
        vec![left, right]
    }

    pub(crate) fn traced_source_value(runtime: &InstrumentRuntime, frame: u64) -> f32 {
        let handle = runtime
            .compiled
            .parameter_handle("layer.body.tuning")
            .expect("tuning parameter");
        let context = ProcessContext {
            absolute_frame: frame,
            tempo_bpm: 120.0,
            beat_position: 0.0,
            bar_position: 0.0,
            time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
            transport_state: sonalloy_runtime::process::TransportState::Playing,
        };
        let mut observations = Vec::new();
        runtime
            .trace_parameter(handle, frame, context, &mut observations)
            .expect("trace source");
        observations
            .first()
            .and_then(|observation| observation.routes.first())
            .expect("source route")
            .raw
    }

    #[test]
    pub(crate) fn transport_phase_wrap_and_bar_boundaries_use_their_own_units() {
        let definition_for = |source: &str| {
            let mut definition = definition();
            definition.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
                sources: Vec::new(),
                routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                    source: source.to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 120.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                }],
            });
            definition
        };
        let beat_context = ProcessContext {
            absolute_frame: 0,
            tempo_bpm: 120.0,
            beat_position: 0.99,
            bar_position: 0.2475,
            time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
            transport_state: sonalloy_runtime::process::TransportState::Playing,
        };
        let mut beat_runtime = runtime_with(&definition_for("transport_beat_phase"));
        prepare(&mut beat_runtime);
        assert_eq!(
            beat_runtime.transport_boundary_remaining(beat_context, 0, 48_000.0, 256),
            Some(240)
        );
        beat_runtime
            .advance_shared(240, beat_context, 0, 48_000.0, ExternalAudioBlock::new(&[]))
            .expect("beat phase span");
        let beat_span = beat_runtime.scratch.instrument_source_spans[0];
        assert!((beat_span.start - 0.99).abs() < 1.0e-6);
        assert!((beat_span.end - 1.0).abs() < 1.0e-6);

        let stopped_context = ProcessContext {
            transport_state: sonalloy_runtime::process::TransportState::Stopped,
            ..beat_context
        };
        let mut stopped_runtime = runtime_with(&definition_for("transport_beat_phase"));
        prepare(&mut stopped_runtime);
        assert_eq!(
            stopped_runtime.transport_boundary_remaining(stopped_context, 0, 48_000.0, 256),
            None
        );
        stopped_runtime
            .advance_shared(
                240,
                stopped_context,
                0,
                48_000.0,
                ExternalAudioBlock::new(&[]),
            )
            .expect("stopped beat phase span");
        let stopped_span = stopped_runtime.scratch.instrument_source_spans[0];
        assert!((stopped_span.start - 0.99).abs() < 1.0e-6);
        assert!((stopped_span.end - 0.99).abs() < 1.0e-6);

        let mut bar_runtime = runtime_with(&definition_for("transport_bar_phase"));
        prepare(&mut bar_runtime);
        let bar_context = ProcessContext {
            beat_position: 0.0,
            bar_position: 0.999,
            ..beat_context
        };
        for (time_signature, expected_frames) in [
            (sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE, 96),
            (
                sonalloy_runtime::process::TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
                84,
            ),
            (
                sonalloy_runtime::process::TimeSignature {
                    numerator: 1,
                    denominator: 8,
                },
                12,
            ),
        ] {
            let context = ProcessContext {
                time_signature,
                ..bar_context
            };
            assert_eq!(
                bar_runtime.transport_boundary_remaining(context, 0, 48_000.0, 256),
                Some(expected_frames)
            );
        }
        bar_runtime
            .advance_shared(96, bar_context, 0, 48_000.0, ExternalAudioBlock::new(&[]))
            .expect("bar phase span");
        let bar_span = bar_runtime.scratch.instrument_source_spans[0];
        assert!((bar_span.start - 0.999).abs() < 1.0e-6);
        assert!((bar_span.end - 1.0).abs() < 1.0e-6);
    }

    fn process_with_stack_output(
        runtime: &mut InstrumentRuntime,
        absolute_frame: u64,
        events: &[ProcessEvent],
    ) {
        const FRAMES: usize = 64;
        let mut left = [0.0_f32; FRAMES];
        let mut right = [0.0_f32; FRAMES];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        runtime
            .process(ProcessBlock {
                frames: FRAMES,
                context: sonalloy_runtime::process::ProcessContext {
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
            .expect("process succeeds");
    }

    fn process_with_external_stack_output(
        runtime: &mut InstrumentRuntime,
        absolute_frame: u64,
        events: &[ProcessEvent],
    ) {
        const FRAMES: usize = 64;
        let mut left = [0.0_f32; FRAMES];
        let mut right = [0.0_f32; FRAMES];
        let external_left = [0.5_f32; FRAMES];
        let external_right = [-0.25_f32; FRAMES];
        let input: [&[f32]; 2] = [&external_left, &external_right];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        runtime
            .process(ProcessBlock {
                frames: FRAMES,
                context: sonalloy_runtime::process::ProcessContext {
                    absolute_frame,
                    tempo_bpm: 120.0,
                    beat_position: 0.0,
                    bar_position: 0.0,
                    time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                    transport_state: sonalloy_runtime::process::TransportState::Playing,
                },
                events,
                input: &input,
                output: &mut output,
            })
            .expect("process succeeds");
    }

    fn write_pcm_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().expect("fixture directory creates");
        let path = directory.path().join("fixture.wav");
        let samples = (0..128)
            .map(|index| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
                {
                    (30_000.0 * (std::f32::consts::TAU * index as f32 / 64.0).sin()) as i16
                }
            })
            .collect::<Vec<_>>();
        let payload_length = u32::try_from(samples.len() * 2).expect("fixture fits RIFF");
        let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_length).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&96_000_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_length.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, bytes).expect("fixture WAV writes");
        (directory, path)
    }

    fn sample_stretch_definition(
        path: &std::path::Path,
    ) -> sonalloy_schema::definition::InstrumentDefinition {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Sample(
            sonalloy_schema::definition::SampleDefinition {
                interpolation: sonalloy_schema::definition::SampleInterpolation::Cubic,
                note_off_behavior: sonalloy_schema::definition::SampleNoteOffBehavior::Release,
                normalize: None,
                zones: vec![sonalloy_schema::definition::SampleZoneDefinition {
                    id: "stretch".to_owned(),
                    asset: sonalloy_schema::definition::AssetReference {
                        path: path.to_string_lossy().into_owned(),
                        sha256: None,
                    },
                    root_note: 60,
                    pitch_tracking: true,
                    gain_db: 0.0,
                    key_min: 0,
                    key_max: 127,
                    velocity_min: 1,
                    velocity_max: 127,
                    round_robin_group: None,
                    playback: sonalloy_schema::definition::SampleZonePlaybackDefinition {
                        region: sonalloy_schema::definition::SampleRegionDefinition {
                            start_seconds: 0.0,
                            end_seconds: None,
                        },
                        direction: sonalloy_schema::definition::SamplePlaybackDirection::Forward,
                        r#loop: None,
                        time: sonalloy_schema::definition::SampleTimeDefinition::FixedStretch {
                            ratio: 1.0,
                            stretch: sonalloy_schema::definition::SampleStretchOptions::default(),
                        },
                    },
                }],
            },
        );
        source
    }

    type AllocationProcess = fn(&mut InstrumentRuntime, u64, &[ProcessEvent]);

    struct AllocationCase {
        name: &'static str,
        runtime: InstrumentRuntime,
        events: Vec<ProcessEvent>,
        process: AllocationProcess,
        start_frame: u64,
        measured_blocks: usize,
        _directory: Option<tempfile::TempDir>,
    }

    fn assert_no_realtime_allocation(case: AllocationCase) {
        let AllocationCase {
            name,
            mut runtime,
            events,
            process,
            start_frame,
            measured_blocks,
            _directory,
        } = case;
        let allocations = crate::allocator::count_allocations(|| {
            for block in 0..measured_blocks {
                let block_events: &[ProcessEvent] = if block == 0 { &events } else { &[] };
                process(
                    &mut runtime,
                    start_frame + u64::try_from(block * 64).expect("block frame fits"),
                    block_events,
                );
            }
        });
        assert_eq!(
            allocations, 0,
            "{name} allocated during realtime processing"
        );
    }

    #[test]
    fn realtime_render_cases_do_not_allocate_after_prepare() {
        for case in [
            allocation_case_idle_note_on(),
            allocation_case_processor_expansion(),
            allocation_case_external_cross_synthesis(),
            allocation_case_wavetable(),
            allocation_case_stretch(),
            allocation_case_operator(),
            allocation_case_complex_oscillator(),
            allocation_case_additive_sixteen_voice(),
            allocation_case_formant_sixteen_voice(),
            allocation_case_spectral_sixteen_voice(),
            allocation_case_voice_stealing(),
        ] {
            assert_no_realtime_allocation(case);
        }
    }

    fn allocation_case_idle_note_on() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            },
            ProcessEvent {
                sample_offset: 1,
                kind: ProcessEventKind::SustainPedal { down: true },
            },
            ProcessEvent {
                sample_offset: 2,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            },
            ProcessEvent {
                sample_offset: 3,
                kind: ProcessEventKind::SustainPedal { down: false },
            },
        ];

        let _ = process(&mut runtime, 64, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "basic note on",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn allocation_case_processor_expansion() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].processors = vec![
            sonalloy_schema::definition::ProcessorDefinition::Eq(
                sonalloy_schema::definition::EqProcessorDefinition {
                    id: "layer_eq".to_owned(),
                    low_frequency_hz: 120.0,
                    low_gain_db: 2.0,
                    mid_frequency_hz: 1_000.0,
                    mid_gain_db: -2.0,
                    mid_q: 1.0,
                    high_frequency_hz: 8_000.0,
                    high_gain_db: 1.0,
                    low_q: std::f32::consts::FRAC_1_SQRT_2,
                    high_q: std::f32::consts::FRAC_1_SQRT_2,
                    high_pass_hz: None,
                    high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
                    low_pass_hz: None,
                    low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Resonator(
                sonalloy_schema::definition::ResonatorProcessorDefinition {
                    id: "layer_ring".to_owned(),
                    frequency_hz: 220.0,
                    decay_seconds: 0.4,
                    damping: 0.3,
                    mix: 0.2,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Bitcrusher(
                sonalloy_schema::definition::BitcrusherProcessorDefinition {
                    id: "layer_crush".to_owned(),
                    bit_depth: 8.0,
                    sample_rate_ratio: 0.5,
                    mix: 0.2,
                    dither: true,
                    post_filter_hz: None,
                },
            ),
        ];
        source.voice_processors = vec![
            sonalloy_schema::definition::ProcessorDefinition::Eq(
                sonalloy_schema::definition::EqProcessorDefinition {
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
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Resonator(
                sonalloy_schema::definition::ResonatorProcessorDefinition {
                    id: "voice_ring".to_owned(),
                    frequency_hz: 440.0,
                    decay_seconds: 0.2,
                    damping: 0.5,
                    mix: 0.1,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Compressor(
                sonalloy_schema::definition::CompressorProcessorDefinition {
                    id: "voice_compressor".to_owned(),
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
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Limiter(
                sonalloy_schema::definition::LimiterProcessorDefinition {
                    id: "voice_limiter".to_owned(),
                    ceiling_db: -1.0,
                    release_ms: 80.0,
                    input_gain_db: 0.0,
                    lookahead_ms: 2.5,
                    true_peak: true,
                    hold_ms: 2.0,
                },
            ),
        ];
        source.global_processors = vec![
            sonalloy_schema::definition::ProcessorDefinition::Eq(
                sonalloy_schema::definition::EqProcessorDefinition {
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
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Chorus(
                sonalloy_schema::definition::ChorusProcessorDefinition {
                    id: "chorus".to_owned(),
                    delay_ms: 15.0,
                    rate_hz: 0.35,
                    depth: 0.65,
                    feedback: 0.1,
                    width: 0.8,
                    mix: 0.3,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Flanger(
                sonalloy_schema::definition::FlangerProcessorDefinition {
                    id: "flanger".to_owned(),
                    delay_ms: 2.0,
                    rate_hz: 0.25,
                    depth: 0.8,
                    feedback: 0.55,
                    width: 0.5,
                    through_zero: false,
                    mix: 0.2,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Phaser(
                sonalloy_schema::definition::PhaserProcessorDefinition {
                    id: "phaser".to_owned(),
                    stages: 6,
                    center_hz: 900.0,
                    sweep_octaves: 3.0,
                    rate_hz: 0.3,
                    depth: 0.8,
                    feedback: 0.4,
                    width: 0.7,
                    mix: 0.2,
                },
            ),
        ];
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        process_with_stack_output(&mut runtime, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "processor chain",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn allocation_case_external_cross_synthesis() -> AllocationCase {
        let mut source = definition();
        source.external_audio = Some(sonalloy_schema::definition::ExternalAudioInputDefinition {
            channels: sonalloy_schema::definition::ExternalAudioChannels::Stereo,
        });
        source.voice_processors = vec![sonalloy_schema::definition::ProcessorDefinition::Filter(
            sonalloy_schema::definition::FilterProcessorDefinition {
                id: "tone".to_owned(),
                mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
                cutoff_hz: 12_000.0,
                resonance: 0.12,
            },
        )];
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![
                sonalloy_schema::definition::ModulationSourceDefinition::EnvelopeFollower(
                    sonalloy_schema::definition::EnvelopeFollowerDefinition {
                        id: "input_env".to_owned(),
                        attack_ms: 2.0,
                        release_ms: 120.0,
                        input_gain_db: 0.0,
                    },
                ),
            ],
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "input_env".to_owned(),
                target: "voice.processor.tone.cutoff".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 2.2,
                    unit: sonalloy_schema::parameter::ModulationUnit::Octaves,
                },
                curve: sonalloy_schema::definition::ModulationCurve::SmoothStep,
                depth_control: None,
            }],
        });
        source.global_processors = vec![
            sonalloy_schema::definition::ProcessorDefinition::Vocoder(
                sonalloy_schema::definition::VocoderProcessorDefinition {
                    id: "vocoder".to_owned(),
                    attack_ms: 8.0,
                    release_ms: 80.0,
                    modulator_gain_db: 0.0,
                    output_gain_db: -3.0,
                    unvoiced_mix: 0.25,
                    mix: 1.0,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::SpectralMorph(
                sonalloy_schema::definition::SpectralMorphProcessorDefinition {
                    id: "morph".to_owned(),
                    morph: 0.5,
                    output_gain_db: -3.0,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Compressor(
                sonalloy_schema::definition::CompressorProcessorDefinition {
                    id: "post_morph_duck".to_owned(),
                    threshold_db: -24.0,
                    ratio: 6.0,
                    attack_ms: 8.0,
                    release_ms: 180.0,
                    knee_db: 6.0,
                    makeup_gain_db: 0.0,
                    mix: 1.0,
                    detector:
                        sonalloy_schema::definition::DynamicsDetectorDefinition::ExternalAudio,
                    detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
                    rms_window_ms: 10.0,
                    sidechain_hpf_hz: 0.0,
                    stereo_link: 1.0,
                    auto_release: true,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Delay(
                sonalloy_schema::definition::DelayProcessorDefinition {
                    id: "space".to_owned(),
                    time: sonalloy_schema::definition::DelayTimeDefinition {
                        value: 0.18,
                        unit: sonalloy_schema::definition::DelayTimeUnit::Seconds,
                    },
                    feedback_mode: sonalloy_schema::definition::DelayFeedbackMode::Stereo,
                    feedback: 0.18,
                    taps: vec![],
                    low_pass_hz: 12_000.0,
                    high_pass_hz: 80.0,
                    drive: 0.0,
                    modulation: 0.0,
                    mix: 0.12,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Limiter(
                sonalloy_schema::definition::LimiterProcessorDefinition {
                    id: "ceiling".to_owned(),
                    ceiling_db: -1.0,
                    release_ms: 80.0,
                    input_gain_db: -3.0,
                    lookahead_ms: 2.5,
                    true_peak: true,
                    hold_ms: 2.0,
                },
            ),
        ];
        let mut runtime = external_runtime_with(&source);
        runtime
            .prepare(ProcessSpec::new(48_000.0, 64, 2, 2).expect("valid spec"))
            .expect("prepare");
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        process_with_external_stack_output(&mut runtime, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "external audio",
            runtime,
            events: event.to_vec(),
            process: process_with_external_stack_output,
            start_frame: 0,
            measured_blocks: 20,
            _directory: None,
        }
    }

    fn allocation_case_wavetable() -> AllocationCase {
        let (directory, path) = write_pcm_fixture();
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Wavetable(
            sonalloy_schema::definition::WavetableDefinition {
                asset: sonalloy_schema::definition::AssetReference {
                    path: path.to_string_lossy().into_owned(),
                    sha256: None,
                },
                frame_length: 64,
                channel_mode: sonalloy_schema::definition::MonoChannelMode::Mid,
                position: 0.0,
                phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                phase: 0.0,
                frame_phase_mode: sonalloy_schema::definition::WavetableFramePhaseMode::Preserve,
                unison: None,
            },
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "wavetable",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: Some(directory),
        }
    }

    fn allocation_case_stretch() -> AllocationCase {
        let (directory, path) = write_pcm_fixture();
        let source = sample_stretch_definition(&path);
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "stretch",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: Some(directory),
        }
    }

    fn allocation_case_operator() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        let envelope = sonalloy_schema::definition::AdsrDefinition {
            attack_seconds: 0.0,
            decay_seconds: 0.1,
            sustain_level: 1.0,
            release_seconds: 0.01,
            attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
            decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
            release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
            decay_depth_db: 60.0,
            declick: true,
        };
        source.layers[0].generator =
            sonalloy_schema::definition::GeneratorDefinition::OperatorModulation(
                sonalloy_schema::definition::OperatorModulationDefinition {
                    mode: sonalloy_schema::definition::OperatorModulationMode::Phase,
                    algorithm: sonalloy_schema::definition::OperatorAlgorithm::Stack4,
                    operators: vec![
                        sonalloy_schema::definition::OperatorDefinition {
                            ratio: 1.0,
                            detune_cents: 0.0,
                            level: 0.9,
                            modulation_amount: 0.0,
                            feedback: 0.0,
                            phase: 0.0,
                            envelope,
                        },
                        sonalloy_schema::definition::OperatorDefinition {
                            ratio: 2.0,
                            detune_cents: 0.0,
                            level: 0.0,
                            modulation_amount: 2.0,
                            feedback: 0.0,
                            phase: 0.0,
                            envelope,
                        },
                        sonalloy_schema::definition::OperatorDefinition {
                            ratio: 3.0,
                            detune_cents: 0.0,
                            level: 0.0,
                            modulation_amount: 2.0,
                            feedback: 0.0,
                            phase: 0.0,
                            envelope,
                        },
                        sonalloy_schema::definition::OperatorDefinition {
                            ratio: 5.0,
                            detune_cents: 0.0,
                            level: 0.0,
                            modulation_amount: 2.0,
                            feedback: 0.2,
                            phase: 0.0,
                            envelope,
                        },
                    ],
                    phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                    unison: None,
                    oversampling: sonalloy_schema::definition::OversamplingModeDefinition::X2,
                },
            );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "operator",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: None,
        }
    }

    fn allocation_case_complex_oscillator() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Oscillator(
            sonalloy_schema::definition::OscillatorDefinition {
                waveform: sonalloy_schema::definition::OscillatorWaveform::Sine,
                phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                phase: 0.0,
                hard_sync: None,
                waveshaping: None,
                phase_distortion: Some(sonalloy_schema::definition::PhaseDistortionDefinition {
                    amount: 0.5,
                }),
                wavefold: Some(sonalloy_schema::definition::WavefoldDefinition { amount: 0.35 }),
                feedback: Some(sonalloy_schema::definition::OscillatorFeedbackDefinition {
                    amount: 0.2,
                }),
                unison: None,
                nonlinear_scope: sonalloy_schema::definition::NonlinearScopeDefinition::default(),
            },
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 0, &event);
        runtime.reset().expect("reset");

        AllocationCase {
            name: "complex oscillator",
            runtime,
            events: event.to_vec(),
            process: process_with_stack_output,
            start_frame: 0,
            measured_blocks: 1,
            _directory: None,
        }
    }

    fn allocation_case_additive_sixteen_voice() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 16,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Additive(
            sonalloy_schema::definition::AdditiveDefinition {
                phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                morph: 0.0,
                spectrum_tilt_db_per_octave: -3.0,
                inharmonicity: 0.25,
                partials: (0usize..64)
                    .map(
                        |index| sonalloy_schema::definition::AdditivePartialDefinition {
                            id: format!("partial_{index}"),
                            ratio: f32::from(u16::try_from(index).expect("partial index fits"))
                                + 1.0,
                            amplitude_a: 1.0
                                / (f32::from(u16::try_from(index).expect("partial index fits"))
                                    + 1.0),
                            amplitude_b: 0.75
                                / (f32::from(u16::try_from(index).expect("partial index fits"))
                                    + 1.0),
                            phase: 0.0,
                            envelope: None,
                        },
                    )
                    .collect(),
            },
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let first_events: Vec<ProcessEvent> = (0usize..16)
            .map(|index| ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: u64::try_from(index).expect("voice index fits in note id") + 1,
                    note_number: 48
                        + u8::try_from(index).expect("voice index fits in MIDI note number"),
                    velocity: 100,
                },
            })
            .collect();
        let steal_event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 17,
                note_number: 72,
                velocity: 100,
            },
        }];
        process_with_stack_output(&mut runtime, 0, &first_events);
        runtime.reset().expect("reset");
        process_with_stack_output(&mut runtime, 0, &first_events);

        AllocationCase {
            name: "additive 16 voices",
            runtime,
            events: steal_event.to_vec(),
            process: process_with_stack_output,
            start_frame: 64,
            measured_blocks: 1,
            _directory: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn allocation_case_formant_sixteen_voice() -> AllocationCase {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 16,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Formant(
            sonalloy_schema::definition::FormantDefinition {
                phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                partial_count: 64,
                vowel_position: 0.0,
                formant_shift_cents: 0.0,
                throat: 0.5,
                spectral_tilt_db_per_octave: -6.0,
                aspiration: 0.0,
                profiles: vec![
                    sonalloy_schema::definition::FormantProfileDefinition {
                        id: "a".to_owned(),
                        formants: vec![
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 800.0,
                                bandwidth_hz: 80.0,
                                gain_db: 0.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 1_200.0,
                                bandwidth_hz: 100.0,
                                gain_db: -5.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 2_500.0,
                                bandwidth_hz: 120.0,
                                gain_db: -10.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 3_500.0,
                                bandwidth_hz: 140.0,
                                gain_db: -15.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 5_000.0,
                                bandwidth_hz: 160.0,
                                gain_db: -20.0,
                            },
                        ],
                    },
                    sonalloy_schema::definition::FormantProfileDefinition {
                        id: "i".to_owned(),
                        formants: vec![
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 300.0,
                                bandwidth_hz: 60.0,
                                gain_db: 0.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 2_200.0,
                                bandwidth_hz: 100.0,
                                gain_db: -5.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 3_000.0,
                                bandwidth_hz: 120.0,
                                gain_db: -10.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 4_000.0,
                                bandwidth_hz: 140.0,
                                gain_db: -15.0,
                            },
                            sonalloy_schema::definition::FormantBandDefinition {
                                frequency_hz: 5_000.0,
                                bandwidth_hz: 160.0,
                                gain_db: -20.0,
                            },
                        ],
                    },
                ],
            },
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let first_events: Vec<ProcessEvent> = (0usize..16)
            .map(|index| ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: u64::try_from(index).expect("voice index fits in note id") + 1,
                    note_number: 48
                        + u8::try_from(index).expect("voice index fits in MIDI note number"),
                    velocity: 100,
                },
            })
            .collect();
        let steal_event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 17,
                note_number: 72,
                velocity: 100,
            },
        }];
        process_with_stack_output(&mut runtime, 0, &first_events);
        runtime.reset().expect("reset");
        process_with_stack_output(&mut runtime, 0, &first_events);

        AllocationCase {
            name: "formant 16 voices",
            runtime,
            events: steal_event.to_vec(),
            process: process_with_stack_output,
            start_frame: 64,
            measured_blocks: 1,
            _directory: None,
        }
    }

    fn allocation_case_spectral_sixteen_voice() -> AllocationCase {
        let definition_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/instruments/spectral-generator-reference.json");
        let mut source: sonalloy_schema::definition::InstrumentDefinition = serde_json::from_str(
            &std::fs::read_to_string(definition_path).expect("spectral reference reads"),
        )
        .expect("spectral reference parses");
        let asset_directory =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/assets");
        let sonalloy_schema::definition::GeneratorDefinition::Spectral(spectral) =
            &mut source.layers[0].generator
        else {
            panic!("spectral reference uses a Spectral generator");
        };
        spectral.asset_a.path = asset_directory
            .join("spectral-reference-a.wav")
            .to_string_lossy()
            .into_owned();
        spectral.asset_b = Some(sonalloy_schema::definition::AssetReference {
            path: asset_directory
                .join("spectral-reference-b.wav")
                .to_string_lossy()
                .into_owned(),
            sha256: None,
        });
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 16,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let first_events: Vec<ProcessEvent> = (0usize..16)
            .map(|index| ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: u64::try_from(index).expect("voice index fits in note id") + 1,
                    note_number: 48
                        + u8::try_from(index).expect("voice index fits in MIDI note number"),
                    velocity: 100,
                },
            })
            .collect();
        let steal_event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 17,
                note_number: 72,
                velocity: 100,
            },
        }];
        process_with_stack_output(&mut runtime, 0, &first_events);
        runtime.reset().expect("reset");
        process_with_stack_output(&mut runtime, 0, &first_events);

        AllocationCase {
            name: "spectral 16 voices",
            runtime,
            events: steal_event.to_vec(),
            process: process_with_stack_output,
            start_frame: 64,
            measured_blocks: 1,
            _directory: None,
        }
    }

    fn allocation_case_voice_stealing() -> AllocationCase {
        let mut source = modulated_steal_definition();
        source.layers[0].choke_group = Some("hat".to_owned());
        if let sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            choke_groups, ..
        } = &mut source.performance
        {
            choke_groups
                .push(sonalloy_schema::definition::ChokeGroupDefinition { keys: vec![60, 64] });
        }
        for route in &mut source.modulation.as_mut().expect("modulation").routes {
            route.depth_control =
                Some(sonalloy_schema::definition::ModulationDepthControl::ModWheel);
        }
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let first_event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let parameter = runtime
            .compiled()
            .parameter_handle("layer.body.pan")
            .expect("pan");
        let second_event = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 64,
                    velocity: 100,
                },
            },
            ProcessEvent {
                sample_offset: 1,
                kind: ProcessEventKind::ParameterRamp {
                    catalog_revision: runtime.compiled().parameter_catalog_revision(),
                    parameter,
                    from_normalized: 0.0,
                    to_normalized: 1.0,
                    duration_frames: 301,
                },
            },
            ProcessEvent {
                sample_offset: 2,
                kind: ProcessEventKind::ModWheel { value: 1.0 },
            },
        ];

        let _ = process(&mut runtime, 64, 0, &first_event);
        let _ = process(&mut runtime, 64, 64, &second_event);
        runtime.reset().expect("reset");
        let _ = process(&mut runtime, 64, 0, &first_event);

        AllocationCase {
            name: "voice stealing, choke, and parameter ramp",
            runtime,
            events: second_event.to_vec(),
            process: process_with_stack_output,
            start_frame: 64,
            measured_blocks: 6,
            _directory: None,
        }
    }

    #[test]
    fn adaptive_sub_quantum_tracks_high_rate_lfo_and_envelope_follower() {
        use sonalloy_schema::definition::{
            AnalogDriftDefinition, EnvelopeFollowerDefinition, ExternalAudioChannels,
            ExternalAudioInputDefinition, LfoDefinition, LfoPhaseMode, LfoWaveform,
            ModulationCurve, ModulationDefinition, ModulationDepthDefinition,
            ModulationRateDefinition, ModulationRateUnit, ModulationRouteDefinition,
            ModulationSourceDefinition,
        };
        let gain_route = |source: &str| ModulationRouteDefinition {
            source: source.to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 6.0,
                unit: sonalloy_schema::parameter::ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        };
        let lfo_quantum = |rate_hz: f32,
                           phase_mode: LfoPhaseMode,
                           analog_drift: Option<AnalogDriftDefinition>,
                           start_note: bool| {
            let mut def = definition();
            def.modulation = Some(ModulationDefinition {
                sources: vec![ModulationSourceDefinition::Lfo(LfoDefinition {
                    id: "lfo".to_owned(),
                    waveform: LfoWaveform::Sine,
                    rate: ModulationRateDefinition {
                        value: rate_hz,
                        unit: ModulationRateUnit::PerSecond,
                    },
                    phase: 0.0,
                    phase_mode,
                })],
                routes: vec![gain_route("lfo")],
            });
            def.analog_drift = analog_drift;
            let mut runtime = runtime_with(&def);
            prepare(&mut runtime);
            if start_note {
                let note = ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                };
                runtime.apply_event(note, 0, true, true).expect("note");
            }
            runtime.active_quantum_frames(120.0, 48_000.0, false)
        };
        assert_eq!(
            lfo_quantum(40.0, LfoPhaseMode::Reset, None, false),
            SUB_QUANTUM_FRAMES
        );
        assert_eq!(
            lfo_quantum(1.0, LfoPhaseMode::Reset, None, false),
            QUANTUM_FRAMES
        );
        let drift = AnalogDriftDefinition {
            pitch_cents: 6.0,
            filter_cents: 12.0,
            rate_hz: 0.5,
            seed: 7,
        };
        assert_eq!(
            lfo_quantum(0.23, LfoPhaseMode::FreeRun, Some(drift), true),
            QUANTUM_FRAMES
        );
        assert_eq!(
            lfo_quantum(40.0, LfoPhaseMode::FreeRun, None, false),
            SUB_QUANTUM_FRAMES
        );

        let mut follower = definition();
        follower.external_audio = Some(ExternalAudioInputDefinition {
            channels: ExternalAudioChannels::Stereo,
        });
        follower.modulation = Some(ModulationDefinition {
            sources: vec![ModulationSourceDefinition::EnvelopeFollower(
                EnvelopeFollowerDefinition {
                    id: "follower".to_owned(),
                    attack_ms: 1.0,
                    release_ms: 20.0,
                    input_gain_db: 0.0,
                },
            )],
            routes: vec![gain_route("follower")],
        });
        let mut follower_runtime = external_runtime_with(&follower);
        follower_runtime
            .prepare(ProcessSpec::new(48_000.0, 257, 2, 2).expect("external spec"))
            .expect("external runtime prepares");
        assert_eq!(
            follower_runtime.active_quantum_frames(120.0, 48_000.0, true),
            SUB_QUANTUM_FRAMES
        );
        assert_eq!(
            follower_runtime.active_quantum_frames(120.0, 48_000.0, false),
            QUANTUM_FRAMES
        );
    }

    #[test]
    fn a_running_ramp_keeps_normal_multi_frame_spans() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let parameter = runtime
            .compiled()
            .parameter_handle("layer.body.pan")
            .expect("pan");
        let from_normalized = runtime.parameter_states[parameter.index()].current();
        runtime
            .apply_event(
                ProcessEventKind::ParameterRamp {
                    catalog_revision: runtime.compiled().parameter_catalog_revision(),
                    parameter,
                    from_normalized,
                    to_normalized: 1.0,
                    duration_frames: 500,
                },
                0,
                true,
                true,
            )
            .expect("ramp starts");

        let mut left = vec![0.0; 257];
        let mut right = vec![0.0; 257];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        let block = ProcessBlock {
            frames: 257,
            context: ProcessContext {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events: &[],
            input: &[],
            output: &mut output,
        };
        assert_eq!(runtime.next_span_end(&block, 0, 0).expect("span end"), 32);
    }

    #[test]
    pub(crate) fn prepare_requires_the_compiled_sample_rate_but_allows_block_size_changes() {
        let mut runtime = runtime();
        runtime
            .prepare(ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec"))
            .expect("matching sample rate and changed block size are valid");
    }

    #[test]
    pub(crate) fn prepare_rejects_a_sample_rate_different_from_compile_time() {
        let mut runtime = runtime();
        let error = runtime
            .prepare(ProcessSpec::new(44_100.0, 257, 0, 2).expect("valid process spec"))
            .expect_err("a compiled instrument cannot be prepared at another sample rate");
        assert_eq!(
            error,
            ProcessError::SampleRateMismatch {
                compiled: 48_000.0,
                requested: 44_100.0,
            }
        );
    }

    #[test]
    pub(crate) fn failed_sample_rate_prepare_invalidates_previous_runtime_and_allows_reprepare() {
        let mut runtime = runtime();
        let valid_spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec");
        runtime
            .prepare(valid_spec)
            .expect("initial runtime preparation");
        assert!(runtime.voice_count() > 0);

        assert_eq!(
            runtime.prepare(ProcessSpec::new(44_100.0, 64, 0, 2).expect("valid process spec")),
            Err(ProcessError::SampleRateMismatch {
                compiled: 48_000.0,
                requested: 44_100.0,
            })
        );
        assert_eq!(runtime.voice_count(), 0);
        assert_eq!(runtime.absolute_frame, 0);

        let mut left = [1.0_f32; 8];
        let mut right = [1.0_f32; 8];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        assert_eq!(
            runtime.process(ProcessBlock {
                frames: 8,
                context: sonalloy_runtime::process::ProcessContext {
                    absolute_frame: 0,
                    tempo_bpm: 120.0,
                    beat_position: 0.0,
                    bar_position: 0.0,
                    time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                    transport_state: sonalloy_runtime::process::TransportState::Playing,
                },
                events: &[],
                input: &[],
                output: &mut output,
            }),
            Err(ProcessError::NotPrepared)
        );
        assert!(left.iter().all(|sample| sample.abs() < f32::EPSILON));
        assert!(right.iter().all(|sample| sample.abs() < f32::EPSILON));

        runtime.prepare(valid_spec).expect("runtime re-preparation");
        let _ = process(&mut runtime, 8, 0, &[]);
    }

    #[test]
    pub(crate) fn invalid_prepare_invalidates_previous_runtime_and_allows_reprepare() {
        let mut runtime = runtime();
        let valid_spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec");
        runtime
            .prepare(valid_spec)
            .expect("initial runtime preparation");

        let invalid_spec = ProcessSpec {
            sample_rate: 48_000.0,
            max_block_size: 0,
            input_channels: 0,
            output_channels: 2,
        };
        assert_eq!(
            runtime.prepare(invalid_spec),
            Err(ProcessError::InvalidMaxBlockSize)
        );
        assert_eq!(runtime.voice_count(), 0);
        assert_eq!(runtime.absolute_frame, 0);

        let mut left = [1.0_f32; 8];
        let mut right = [1.0_f32; 8];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        assert_eq!(
            runtime.process(ProcessBlock {
                frames: 8,
                context: sonalloy_runtime::process::ProcessContext {
                    absolute_frame: 0,
                    tempo_bpm: 120.0,
                    beat_position: 0.0,
                    bar_position: 0.0,
                    time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                    transport_state: sonalloy_runtime::process::TransportState::Playing,
                },
                events: &[],
                input: &[],
                output: &mut output,
            }),
            Err(ProcessError::NotPrepared)
        );
        assert!(left.iter().all(|sample| sample.abs() < f32::EPSILON));
        assert!(right.iter().all(|sample| sample.abs() < f32::EPSILON));

        runtime.prepare(valid_spec).expect("runtime re-preparation");
        let _ = process(&mut runtime, 8, 0, &[]);
    }

    #[test]
    fn prepare_accepts_an_instrument_compiled_at_44_1_khz() {
        let result = compile_instrument(
            &definition(),
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(44_100.0, 257, 0, 2).expect("valid spec"),
            },
        );
        let mut runtime = result
            .instrument
            .expect("compiled instrument")
            .instantiate();
        runtime
            .prepare(ProcessSpec::new(44_100.0, 257, 0, 2).expect("valid spec"))
            .expect("matching 44.1 kHz sample rate is valid");
    }

    #[test]
    fn note_timing_is_independent_of_block_size() {
        let mut first = runtime();
        let mut second = runtime();
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        first.prepare(spec).expect("prepare");
        second.prepare(spec).expect("prepare");
        let on = [ProcessEvent {
            sample_offset: 37,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 127,
            },
        }];
        let first_audio = process(&mut first, 128, 0, &on);
        let empty: [ProcessEvent; 0] = [];
        let _ = process(&mut second, 37, 0, &empty);
        let second_audio = process(
            &mut second,
            91,
            37,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        assert!(
            first_audio[0][..37]
                .iter()
                .all(|sample| sample.abs() < 1.0e-6)
        );
        assert!(second_audio[0].iter().any(|sample| sample.abs() > 0.01));
        assert_relative_eq!(first_audio[0][37], second_audio[0][0], epsilon = 1.0e-5);
    }

    #[test]
    fn reset_restarts_the_same_render() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 3,
                note_number: 64,
                velocity: 100,
            },
        }];
        let first = process(&mut runtime, 128, 0, &event);
        runtime.reset().expect("reset");
        let second = process(&mut runtime, 128, 0, &event);
        for (left, right) in first[0].iter().zip(&second[0]) {
            assert_relative_eq!(*left, *right, epsilon = 1.0e-6);
        }
    }

    #[test]
    fn reset_restarts_round_robin_selection_from_the_first_zone() {
        let asset_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/assets/metal-hit.wav")
            .to_string_lossy()
            .into_owned();
        let asset =
            |start_seconds, end_seconds| sonalloy_schema::definition::SampleZoneDefinition {
                id: if start_seconds == 0.0 {
                    "hit_a".to_owned()
                } else {
                    "hit_b".to_owned()
                },
                asset: sonalloy_schema::definition::AssetReference {
                    path: asset_path.clone(),
                    sha256: None,
                },
                root_note: 60,
                key_min: 0,
                key_max: 127,
                velocity_min: 1,
                velocity_max: 127,
                round_robin_group: Some("hits".to_owned()),
                pitch_tracking: true,
                gain_db: 0.0,
                playback: sonalloy_schema::definition::SampleZonePlaybackDefinition {
                    region: sonalloy_schema::definition::SampleRegionDefinition {
                        start_seconds,
                        end_seconds: Some(end_seconds),
                    },
                    direction: sonalloy_schema::definition::SamplePlaybackDirection::Forward,
                    r#loop: None,
                    time: sonalloy_schema::definition::SampleTimeDefinition::Resample,
                },
            };
        let mut source = definition();
        source.layers[0].generator = sonalloy_schema::definition::GeneratorDefinition::Sample(
            sonalloy_schema::definition::SampleDefinition {
                interpolation: sonalloy_schema::definition::SampleInterpolation::Cubic,
                note_off_behavior: sonalloy_schema::definition::SampleNoteOffBehavior::Release,
                normalize: None,
                zones: vec![asset(0.0, 0.08), asset(0.08, 0.16)],
            },
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 3,
                note_number: 60,
                velocity: 100,
            },
        }];
        let first = process(&mut runtime, 128, 0, &event);
        runtime.reset().expect("reset");
        let second = process(&mut runtime, 128, 0, &event);
        for (left, right) in first[0].iter().zip(&second[0]) {
            assert_relative_eq!(*left, *right, epsilon = 1.0e-6);
        }
    }

    pub(crate) fn phase_runtime_with_waveform(
        reset_phase: bool,
        waveform: sonalloy_schema::definition::OscillatorWaveform,
    ) -> InstrumentRuntime {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        source.layers[0].envelope.release_seconds = 0.001;
        match &mut source.layers[0].generator {
            sonalloy_schema::definition::GeneratorDefinition::Oscillator(oscillator) => {
                oscillator.phase_mode = if reset_phase {
                    sonalloy_schema::definition::PhaseMode::Reset
                } else {
                    sonalloy_schema::definition::PhaseMode::FreeRun
                };
                oscillator.waveform = waveform;
            }
            sonalloy_schema::definition::GeneratorDefinition::Sample(_)
            | sonalloy_schema::definition::GeneratorDefinition::Granular(_)
            | sonalloy_schema::definition::GeneratorDefinition::WaveSequence(_)
            | sonalloy_schema::definition::GeneratorDefinition::Noise(_)
            | sonalloy_schema::definition::GeneratorDefinition::PhysicalString(_)
            | sonalloy_schema::definition::GeneratorDefinition::Modal(_)
            | sonalloy_schema::definition::GeneratorDefinition::Additive(_)
            | sonalloy_schema::definition::GeneratorDefinition::Formant(_)
            | sonalloy_schema::definition::GeneratorDefinition::Wavetable(_)
            | sonalloy_schema::definition::GeneratorDefinition::Spectral(_)
            | sonalloy_schema::definition::GeneratorDefinition::OperatorModulation(_) => {
                panic!("test fixture must use an oscillator");
            }
        }
        runtime_with(&source)
    }

    pub(crate) fn phase_runtime(reset_phase: bool) -> InstrumentRuntime {
        phase_runtime_with_waveform(
            reset_phase,
            sonalloy_schema::definition::OscillatorWaveform::Sine,
        )
    }

    pub(crate) fn modulated_steal_definition() -> sonalloy_schema::definition::InstrumentDefinition
    {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        source.layers[0].envelope.release_seconds = 0.25;
        source
            .voice_processors
            .push(sonalloy_schema::definition::ProcessorDefinition::Filter(
                sonalloy_schema::definition::FilterProcessorDefinition {
                    id: "tone".to_owned(),
                    mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
                    cutoff_hz: 2_000.0,
                    resonance: 0.15,
                },
            ));
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![
                sonalloy_schema::definition::ModulationSourceDefinition::Lfo(
                    sonalloy_schema::definition::LfoDefinition {
                        id: "steal_lfo".to_owned(),
                        waveform: sonalloy_schema::definition::LfoWaveform::Triangle,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 37.0,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        phase: 0.0,
                        phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
                    },
                ),
                sonalloy_schema::definition::ModulationSourceDefinition::Envelope(
                    sonalloy_schema::definition::ModEnvelopeDefinition {
                        id: "steal_envelope".to_owned(),
                        attack_seconds: 0.01,
                        decay_seconds: 0.03,
                        sustain_level: 0.4,
                        release_seconds: 0.1,
                        attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
                        decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                        release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                        decay_depth_db: 60.0,
                        declick: true,
                    },
                ),
            ],
            routes: vec![
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "steal_lfo".to_owned(),
                    target: "layer.body.gain".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 36.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Decibels,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "steal_lfo".to_owned(),
                    target: "voice.processor.tone.cutoff".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 2.491_446_5,
                        unit: sonalloy_schema::parameter::ModulationUnit::Octaves,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "steal_envelope".to_owned(),
                    target: "layer.body.tuning".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 240.0,
                        unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                },
            ],
        });
        source
    }

    #[test]
    pub(crate) fn static_and_dynamic_targets_render_finite_audio() {
        let mut static_runtime = runtime();
        prepare(&mut static_runtime);
        let static_audio = process(
            &mut static_runtime,
            128,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            }],
        );
        assert!(
            static_audio
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            static_audio
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 1.0e-6)
        );

        let mut static_filter_definition = modulated_steal_definition();
        static_filter_definition.modulation = None;
        let mut static_filter_runtime = runtime_with(&static_filter_definition);
        prepare(&mut static_filter_runtime);
        let static_filter_audio = process(
            &mut static_filter_runtime,
            128,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            }],
        );
        assert!(
            static_filter_audio
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            static_filter_audio
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 1.0e-6)
        );

        let mut dynamic_runtime = runtime_with(&modulated_steal_definition());
        prepare(&mut dynamic_runtime);
        let dynamic_audio = process(
            &mut dynamic_runtime,
            256,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            }],
        );
        assert!(
            dynamic_audio
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            dynamic_audio
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 1.0e-6)
        );
    }

    pub(crate) fn process_parameter_event(
        runtime: &mut InstrumentRuntime,
        event: ProcessEventKind,
    ) {
        let mut left = [1.0_f32; 32];
        let mut right = [1.0_f32; 32];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        runtime
            .process(ProcessBlock {
                frames: 32,
                context: sonalloy_runtime::process::ProcessContext {
                    absolute_frame: 0,
                    tempo_bpm: 120.0,
                    beat_position: 0.0,
                    bar_position: 0.0,
                    time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                    transport_state: sonalloy_runtime::process::TransportState::Playing,
                },
                events: &[ProcessEvent {
                    sample_offset: 0,
                    kind: event,
                }],
                input: &[],
                output: &mut output,
            })
            .expect("parameter event process");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    pub(crate) fn global_feedback_targets_remain_within_descriptor_limits() {
        let mut source = definition();
        source.global_processors = vec![
            sonalloy_schema::definition::ProcessorDefinition::Delay(
                sonalloy_schema::definition::DelayProcessorDefinition {
                    id: "echo".to_owned(),
                    time: sonalloy_schema::definition::DelayTimeDefinition {
                        value: 0.25,
                        unit: sonalloy_schema::definition::DelayTimeUnit::Seconds,
                    },
                    feedback_mode: sonalloy_schema::definition::DelayFeedbackMode::Stereo,
                    feedback: 0.5,
                    taps: vec![],
                    low_pass_hz: 12_000.0,
                    high_pass_hz: 80.0,
                    drive: 0.0,
                    modulation: 0.0,
                    mix: 0.5,
                },
            ),
            sonalloy_schema::definition::ProcessorDefinition::Reverb(
                sonalloy_schema::definition::ReverbProcessorDefinition {
                    id: "space".to_owned(),
                    pre_delay_seconds: 0.02,
                    decay: 0.5,
                    damping: 0.2,
                    width: 1.0,
                    topology: sonalloy_schema::definition::ReverbTopology::Plate,
                    low_cut_hz: 100.0,
                    early_reflections_mix: 0.25,
                    mix: 0.3,
                },
            ),
        ];
        source.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![],
            routes: vec![
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "mod_wheel".to_owned(),
                    target: "global.processor.echo.feedback".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 0.94,
                        unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                },
                sonalloy_schema::definition::ModulationRouteDefinition {
                    source: "mod_wheel".to_owned(),
                    target: "global.processor.space.decay".to_owned(),
                    depth: sonalloy_schema::definition::ModulationDepthDefinition {
                        value: 0.96,
                        unit: sonalloy_schema::parameter::ModulationUnit::Normalized,
                    },
                    curve: sonalloy_schema::definition::ModulationCurve::Linear,
                    depth_control: None,
                },
            ],
        });
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let delay_feedback = runtime
            .compiled()
            .parameter_handle("global.processor.echo.feedback")
            .expect("delay feedback handle");
        let reverb_decay = runtime
            .compiled()
            .parameter_handle("global.processor.space.decay")
            .expect("reverb decay handle");

        let events = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision: runtime.compiled().parameter_catalog_revision(),
                    parameter: delay_feedback,
                    normalized: 1.0,
                },
            },
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision: runtime.compiled().parameter_catalog_revision(),
                    parameter: reverb_decay,
                    normalized: 1.0,
                },
            },
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::ModWheel { value: 1.0 },
            },
        ];
        let _ = process(&mut runtime, 257, 0, &events);
        let empty: [ProcessEvent; 0] = [];
        let _ = process(&mut runtime, 257, 257, &empty);
        let _ = process(&mut runtime, 257, 514, &empty);
        let _ = process(&mut runtime, 257, 771, &empty);

        match runtime.global_targets[0] {
            ProcessorTargetSpan::Delay { feedback, .. } => {
                assert!(feedback.start <= 0.95);
                assert!(feedback.end <= 0.95);
                assert!(feedback.end > 0.949);
            }
            _ => panic!("first global processor must be delay"),
        }
        match runtime.global_targets[1] {
            ProcessorTargetSpan::Reverb { decay, .. } => {
                assert!(decay.start <= 0.98);
                assert!(decay.end <= 0.98);
                assert!(decay.end > 0.979);
            }
            _ => panic!("second global processor must be reverb"),
        }
    }
}

mod event_tests {
    use approx::assert_relative_eq;

    use crate::support::definition;
    use sonalloy_runtime::process::ProcessError;
    use sonalloy_runtime::process::ProcessEvent;
    use sonalloy_runtime::process::{
        InstrumentProcessor, ProcessBlock, ProcessEventKind, ProcessSpec,
    };
    use sonalloy_runtime::test_internal::RuntimeGeneration;
    use sonalloy_runtime::test_internal::{VoiceRuntime, VoiceState};
    use sonalloy_schema::parameter::ParameterHandle;

    use crate::instrument_tests::{
        compiled, modulated_steal_definition, monophonic_definition, phase_runtime,
        phase_runtime_with_waveform, prepare, process, process_parameter_event, runtime,
        runtime_with, traced_source_value,
    };

    fn note_on(note_id: u64, note_number: u8) -> ProcessEvent {
        ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id,
                note_number,
                velocity: 127,
            },
        }
    }

    fn choke_definition(
        polyphony: u16,
        choke_groups: Vec<sonalloy_schema::definition::ChokeGroupDefinition>,
    ) -> sonalloy_schema::definition::InstrumentDefinition {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups,
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        source
    }

    #[test]
    fn monophonic_uses_last_note_priority_and_returns_to_held_notes() {
        let definition = monophonic_definition(true, None);
        let mut runtime = runtime_with(&definition);
        prepare(&mut runtime);

        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let second_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 64,
                velocity: 90,
            },
        }];
        let second_off = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOff { note_id: 2 },
        }];
        let first_off = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        }];

        process(&mut runtime, 64, 0, &first_note);
        assert_eq!(
            runtime.voices[0].trace_identity().map(|value| value.0),
            Some(1)
        );
        process(&mut runtime, 64, 64, &second_note);
        assert_eq!(
            runtime.voices[0].trace_identity().map(|value| value.0),
            Some(2)
        );
        process(&mut runtime, 64, 128, &second_off);
        assert_eq!(
            runtime.voices[0].trace_identity().map(|value| value.0),
            Some(1)
        );
        process(&mut runtime, 64, 192, &first_off);
        assert_eq!(runtime.voices[0].state(), VoiceState::Releasing);
    }

    #[test]
    fn parameter_ramp_connects_continuously_from_current_value() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let parameter = runtime
            .compiled()
            .parameter_handle("layer.body.pan")
            .expect("pan");
        let revision = runtime.compiled().parameter_catalog_revision();
        let initial = runtime.parameter_states[parameter.index()].current();
        let invalid = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::ParameterRamp {
                catalog_revision: revision,
                parameter,
                from_normalized: 1.1,
                to_normalized: 1.0,
                duration_frames: 19,
            },
        }];
        assert_eq!(
            runtime.validate_parameter_events(&invalid, true),
            Err(ProcessError::InvalidEventValue)
        );
        runtime
            .apply_event(
                ProcessEventKind::ParameterRamp {
                    catalog_revision: revision,
                    parameter,
                    from_normalized: initial,
                    to_normalized: 1.0,
                    duration_frames: 19,
                },
                0,
                true,
                true,
            )
            .expect("ramp starts");
        assert_relative_eq!(
            runtime.parameter_states[parameter.index()].current(),
            initial
        );
        process(&mut runtime, 7, 0, &[]);
        assert_relative_eq!(
            runtime.parameter_states[parameter.index()].current(),
            initial + (1.0 - initial) * 7.0 / 19.0
        );
        process(&mut runtime, 12, 7, &[]);
        assert_relative_eq!(runtime.parameter_states[parameter.index()].current(), 1.0);
        runtime
            .apply_event(
                ProcessEventKind::ParameterChange {
                    catalog_revision: revision,
                    parameter,
                    normalized: 0.0,
                },
                19,
                true,
                true,
            )
            .expect("change");
        assert_relative_eq!(runtime.parameter_states[parameter.index()].current(), 1.0);
        runtime
            .apply_event(
                ProcessEventKind::ParameterRamp {
                    catalog_revision: revision,
                    parameter,
                    from_normalized: 0.6,
                    to_normalized: 0.2,
                    duration_frames: 4,
                },
                19,
                true,
                true,
            )
            .expect("replacement");
        assert_relative_eq!(runtime.parameter_states[parameter.index()].current(), 1.0);
        process(&mut runtime, 4, 19, &[]);
        let after_ramp = runtime.parameter_states[parameter.index()].current();
        assert!(
            after_ramp < 0.65 && after_ramp > 0.5,
            "the distance to from_normalized decays with the parameter smoothing: {after_ramp}"
        );
    }

    #[test]
    fn wheel_multiplies_signed_lfo_depth_without_resetting_phase() {
        let mut source = crate::instrument_tests::modulated_steal_definition();
        let modulation = source.modulation.as_mut().expect("modulation");
        modulation.routes.retain(|route| route.source != "velocity");
        for route in &mut modulation.routes {
            route.depth_control =
                Some(sonalloy_schema::definition::ModulationDepthControl::ModWheel);
            route.depth.value = -route.depth.value.abs();
        }
        let target = modulation.routes[0].target.clone();
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            }],
        );
        let parameter = runtime
            .compiled()
            .parameter_handle(&target)
            .expect("target");
        for wheel in [0.0, 0.5, 1.0] {
            runtime.mod_wheel.reset(wheel);
            let mut observations = Vec::new();
            runtime
                .trace_parameter(
                    parameter,
                    64,
                    sonalloy_runtime::process::ProcessContext {
                        absolute_frame: 64,
                        tempo_bpm: 120.0,
                        beat_position: 0.0,
                        bar_position: 0.0,
                        time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                        transport_state: sonalloy_runtime::process::TransportState::Playing,
                    },
                    &mut observations,
                )
                .expect("trace");
            let route = &observations[0].routes[0];
            assert_relative_eq!(
                route.contribution.value,
                route.shaped * route.depth.value * wheel,
                epsilon = 1.0e-6
            );
            assert!(route.raw.abs() > 0.0);
        }
        let phase_before = traced_source_value(&runtime, 64);
        process(
            &mut runtime,
            64,
            64,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::ModWheel { value: 0.0 },
            }],
        );
        let phase_after = traced_source_value(&runtime, 128);
        assert!((phase_before - phase_after).abs() > 1.0e-6);
    }

    #[test]
    fn choke_stops_only_selected_group_layers_and_does_not_revive_on_release() {
        let mut source = definition();
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.release_seconds = 10.0;
        source.layers[0].trigger.key_min = 60;
        source.layers[0].trigger.key_max = 60;
        source.layers[0].choke_group = Some("hats".to_owned());
        let mut closed = source.layers[0].clone();
        closed.id = "closed".to_owned();
        closed.trigger.key_min = 61;
        closed.trigger.key_max = 61;
        let mut other = source.layers[0].clone();
        other.id = "other".to_owned();
        other.choke_group = Some("other".to_owned());
        source.layers.extend([closed, other]);
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let note = |note_id, note_number| ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id,
                note_number,
                velocity: 100,
            },
        };
        process(&mut runtime, 64, 0, &[note(1, 60)]);
        process(&mut runtime, 64, 64, &[note(3, 62)]);
        assert!(runtime.voices[0].trace_layer_active(0));
        process(&mut runtime, 240, 128, &[note(2, 61)]);
        assert!(!runtime.voices[0].trace_layer_active(0));
        assert!(runtime.voices[0].trace_layer_active(2));
        assert!(runtime.voices[1].trace_layer_active(1));
        process(
            &mut runtime,
            64,
            368,
            &[
                ProcessEvent {
                    sample_offset: 0,
                    kind: ProcessEventKind::SustainPedal { down: true },
                },
                ProcessEvent {
                    sample_offset: 1,
                    kind: ProcessEventKind::NoteOff { note_id: 1 },
                },
                ProcessEvent {
                    sample_offset: 2,
                    kind: ProcessEventKind::SustainPedal { down: false },
                },
            ],
        );
        assert!(!runtime.voices[0].trace_layer_active(0));
        assert!(runtime.voices[1].trace_layer_active(1));
    }

    #[test]
    fn newer_choke_hit_cancels_older_pending_layers() {
        let mut source = choke_definition(2, Vec::new());
        source.layers[0].choke_group = Some("hat".to_owned());
        source.layers[0].envelope.attack_seconds = 0.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        for id in 1..=4 {
            process(&mut runtime, 1, id - 1, &[note_on(id, 60)]);
        }
        process(&mut runtime, 240, 4, &[]);
        assert!(!runtime.voices[0].trace_layer_active(0));
        assert!(runtime.voices[1].trace_layer_active(0));
    }

    #[test]
    fn monophonic_legato_ignores_notes_outside_the_layer_trigger() {
        let mut definition = monophonic_definition(true, Some(0.1));
        definition.layers[0].trigger.key_max = 60;
        let mut runtime = runtime_with(&definition);
        prepare(&mut runtime);

        process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 100,
                },
            }],
        );
        process(
            &mut runtime,
            64,
            64,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 72,
                    velocity: 100,
                },
            }],
        );

        assert_eq!(
            runtime.voices[0].trace_identity().map(|value| value.0),
            Some(1)
        );
        process(
            &mut runtime,
            64,
            128,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            }],
        );
        assert_eq!(runtime.voices[0].state(), VoiceState::Releasing);
    }

    #[test]
    fn legato_preserves_source_phase_and_applies_portamento() {
        let mut definition = monophonic_definition(true, Some(0.1));
        definition.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![
                sonalloy_schema::definition::ModulationSourceDefinition::Lfo(
                    sonalloy_schema::definition::LfoDefinition {
                        id: "legato_lfo".to_owned(),
                        waveform: sonalloy_schema::definition::LfoWaveform::Sine,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 0.5,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        phase: 0.0,
                        phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
                    },
                ),
            ],
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "legato_lfo".to_owned(),
                target: "layer.body.tuning".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 120.0,
                    unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                },
                curve: sonalloy_schema::definition::ModulationCurve::Linear,
                depth_control: None,
            }],
        });
        let mut runtime = runtime_with(&definition);
        prepare(&mut runtime);
        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let second_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 67,
                velocity: 100,
            },
        }];

        process(&mut runtime, 64, 0, &first_note);
        let first_phase = traced_source_value(&runtime, 64);
        process(&mut runtime, 64, 64, &second_note);
        let second_phase = traced_source_value(&runtime, 128);

        assert!((second_phase - first_phase).abs() > 1e-5);
        assert_eq!(
            runtime.voices[0].trace_identity().map(|value| value.0),
            Some(2)
        );
        assert!(runtime.voices[0].portamento_offset_cents() < -650.0);
        assert!(runtime.voices[0].portamento_offset_cents() > -700.0);
    }

    #[test]
    fn non_legato_restarts_voice_source_phase() {
        let mut definition = monophonic_definition(false, None);
        definition.modulation = Some(sonalloy_schema::definition::ModulationDefinition {
            sources: vec![
                sonalloy_schema::definition::ModulationSourceDefinition::Lfo(
                    sonalloy_schema::definition::LfoDefinition {
                        id: "retrigger_lfo".to_owned(),
                        waveform: sonalloy_schema::definition::LfoWaveform::Sine,
                        rate: sonalloy_schema::definition::ModulationRateDefinition {
                            value: 0.5,
                            unit: sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                        },
                        phase: 0.0,
                        phase_mode: sonalloy_schema::definition::LfoPhaseMode::Reset,
                    },
                ),
            ],
            routes: vec![sonalloy_schema::definition::ModulationRouteDefinition {
                source: "retrigger_lfo".to_owned(),
                target: "layer.body.tuning".to_owned(),
                depth: sonalloy_schema::definition::ModulationDepthDefinition {
                    value: 120.0,
                    unit: sonalloy_schema::parameter::ModulationUnit::Cents,
                },
                curve: sonalloy_schema::definition::ModulationCurve::Linear,
                depth_control: None,
            }],
        });
        let mut runtime = runtime_with(&definition);
        prepare(&mut runtime);
        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let second_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 67,
                velocity: 100,
            },
        }];

        process(&mut runtime, 64, 0, &first_note);
        let first_phase = traced_source_value(&runtime, 64);
        process(&mut runtime, 64, 64, &second_note);
        let second_phase = traced_source_value(&runtime, 128);

        assert!((second_phase - first_phase).abs() < 1e-6);
    }

    #[test]
    fn note_lifecycle_produces_stereo_audio_and_release() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let on = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 69,
                velocity: 100,
            },
        }];
        let audio = process(&mut runtime, 128, 0, &on);
        assert!(audio.iter().flatten().any(|sample| sample.abs() > 0.01));
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        let off = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        }];
        let _ = process(&mut runtime, 256, 128, &off);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Releasing));
    }

    #[test]
    fn sustain_holds_a_released_note_until_the_pedal_lifts() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let note_on = |note_id| ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id,
                note_number: 60,
                velocity: 100,
            },
        };
        let note_off = |note_id| ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOff { note_id },
        };
        let pedal = |down| ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::SustainPedal { down },
        };
        let state_of = |runtime: &RuntimeGeneration, note_id: u64| {
            runtime
                .voices
                .iter()
                .find(|voice| voice.trace_identity().is_some_and(|note| note.0 == note_id))
                .map(VoiceRuntime::state)
        };

        let _ = process(&mut runtime, 64, 0, &[note_on(1)]);
        assert_eq!(state_of(&runtime, 1), Some(VoiceState::Active));

        let _ = process(
            &mut runtime,
            64,
            64,
            &[pedal(true), pedal(true), note_off(1)],
        );
        assert_eq!(state_of(&runtime, 1), Some(VoiceState::Active));

        // The pedal is still held here. Reset must clear it, so the plain note cycle
        // below releases normally even though no pedal-up event is ever sent.
        runtime.reset().expect("reset");
        let _ = process(&mut runtime, 64, 0, &[note_on(2)]);
        assert_eq!(state_of(&runtime, 2), Some(VoiceState::Active));
        let _ = process(&mut runtime, 64, 64, &[note_off(2)]);
        assert_eq!(
            state_of(&runtime, 2),
            Some(VoiceState::Releasing),
            "Reset must clear the held pedal state"
        );

        let _ = process(&mut runtime, 64, 128, &[note_on(3)]);
        let _ = process(&mut runtime, 64, 192, &[pedal(true), note_off(3)]);
        assert_eq!(state_of(&runtime, 3), Some(VoiceState::Active));

        let _ = process(&mut runtime, 64, 256, &[pedal(false), pedal(false)]);
        assert_eq!(
            state_of(&runtime, 3),
            Some(VoiceState::Releasing),
            "a repeated pedal-up event must release the held note"
        );

        let _ = process(&mut runtime, 64, 320, &[note_on(4)]);
        let _ = process(&mut runtime, 64, 384, &[pedal(true), pedal(false)]);
        assert_eq!(
            state_of(&runtime, 4),
            Some(VoiceState::Active),
            "a key that is still down must survive a pedal release"
        );
        let _ = process(&mut runtime, 64, 448, &[note_off(4)]);
        assert_eq!(state_of(&runtime, 4), Some(VoiceState::Releasing));
    }

    #[test]
    fn note_on_steals_without_reallocating_prepared_storage() {
        let mut source = definition();
        source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
            polyphony: 1,
            voice_stealing:
                sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
            choke_groups: Vec::new(),
            headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
        };
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let note_layer_capacity = runtime.note_layer_selection.capacity();
        let drain_capacity = runtime.drain_voices.len();

        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 0, &first_note);

        let second_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 64,
                velocity: 100,
            },
        }];
        let _ = process(&mut runtime, 64, 64, &second_note);

        assert_eq!(runtime.note_layer_selection.capacity(), note_layer_capacity);
        assert_eq!(runtime.drain_voices.len(), drain_capacity);
        assert!(
            runtime
                .drain_voices
                .iter()
                .any(|voice| voice.state() == VoiceState::FadingOut)
        );
    }

    #[test]
    fn note_on_activates_only_layers_matching_the_note() {
        let single_layer = definition();
        let mut layered = single_layer.clone();
        let mut non_matching = layered.layers[0].clone();
        non_matching.id = "non_matching".to_owned();
        non_matching.trigger.key_min = 72;
        non_matching.trigger.key_max = 72;
        non_matching.gain_db = 0.0;
        non_matching.envelope.attack_seconds = 0.0;
        non_matching.envelope.decay_seconds = 0.0;
        non_matching.envelope.sustain_level = 1.0;
        layered.layers.push(non_matching);

        let mut single_runtime = runtime_with(&single_layer);
        let mut layered_runtime = runtime_with(&layered);
        prepare(&mut single_runtime);
        prepare(&mut layered_runtime);
        let event = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        }];

        let single_audio = process(&mut single_runtime, 128, 0, &event);
        let layered_audio = process(&mut layered_runtime, 128, 0, &event);

        assert_eq!(single_audio[0], layered_audio[0]);
        assert_eq!(single_audio[1], layered_audio[1]);
    }

    #[test]
    fn releasing_voice_is_selected_before_active_voice() {
        let mut runtime = runtime();
        prepare(&mut runtime);
        let events = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            },
            ProcessEvent {
                sample_offset: 1,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 64,
                    velocity: 127,
                },
            },
            ProcessEvent {
                sample_offset: 2,
                kind: ProcessEventKind::NoteOff { note_id: 1 },
            },
        ];
        let _ = process(&mut runtime, 16, 0, &events);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Releasing));
        assert_eq!(runtime.voice_state(1), Some(VoiceState::Active));
    }

    #[test]
    fn choke_group_note_fades_out_only_voices_of_the_same_group() {
        let mut source = choke_definition(
            4,
            vec![sonalloy_schema::definition::ChokeGroupDefinition { keys: vec![42, 46] }],
        );
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(&mut runtime, 64, 0, &[note_on(1, 46), note_on(2, 60)]);

        let _ = process(&mut runtime, 64, 64, &[note_on(3, 42)]);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert_eq!(
            runtime.voices[0].trace_identity().map(|note| note.0),
            Some(3)
        );
        assert!(
            runtime
                .drain_voices
                .iter()
                .any(|voice| voice.state() == VoiceState::FadingOut)
        );
        let empty: [ProcessEvent; 0] = [];
        for block in 2..8 {
            let _ = process(&mut runtime, 64, block * 64, &empty);
        }
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert_eq!(runtime.voice_state(1), Some(VoiceState::Active));
        assert_eq!(runtime.voice_state(2), Some(VoiceState::Idle));
        assert!(
            runtime
                .drain_voices
                .iter()
                .all(|voice| voice.state() == VoiceState::Idle)
        );
    }

    #[test]
    fn choke_reuses_choked_voice_before_stealing_an_unrelated_voice() {
        let mut source = choke_definition(
            2,
            vec![sonalloy_schema::definition::ChokeGroupDefinition {
                keys: vec![42, 44, 46],
            }],
        );
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        source.layers[0].trigger.key_min = 42;
        source.layers[0].trigger.key_max = 46;
        source.layers[0].choke_group = Some("hats".to_owned());
        let mut unrelated = source.layers[0].clone();
        unrelated.id = "unrelated".to_owned();
        unrelated.trigger.key_min = 60;
        unrelated.trigger.key_max = 60;
        unrelated.choke_group = None;
        source.layers.push(unrelated);
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);

        let _ = process(&mut runtime, 64, 0, &[note_on(1, 46), note_on(2, 60)]);
        let _ = process(&mut runtime, 64, 64, &[note_on(3, 42)]);
        let _ = process(&mut runtime, 64, 128, &[note_on(4, 44)]);

        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert_eq!(runtime.voice_state(1), Some(VoiceState::Active));
        assert_eq!(
            runtime.voices[1].trace_identity().map(|note| note.0),
            Some(2)
        );
        assert!(!runtime.voices[0].contains_note_id(3));
        assert!(runtime.voices[0].contains_note_id(4));

        let empty: [ProcessEvent; 0] = [];
        for block in 3..7 {
            let _ = process(&mut runtime, 64, block * 64, &empty);
        }

        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert_eq!(
            runtime.voices[0].trace_identity().map(|note| note.0),
            Some(4)
        );
        assert_eq!(runtime.voice_state(1), Some(VoiceState::Active));
        assert_eq!(
            runtime.voices[1].trace_identity().map(|note| note.0),
            Some(2)
        );
    }

    #[test]
    fn choke_group_signal_does_not_replace_a_voice_from_another_group() {
        let source = choke_definition(
            3,
            vec![
                sonalloy_schema::definition::ChokeGroupDefinition {
                    keys: vec![42, 44, 46],
                },
                sonalloy_schema::definition::ChokeGroupDefinition { keys: vec![65, 67] },
            ],
        );
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);

        let _ = process(
            &mut runtime,
            64,
            0,
            &[note_on(1, 46), note_on(2, 60), note_on(3, 70)],
        );
        let _ = process(&mut runtime, 64, 64, &[note_on(4, 65)]);
        let _ = process(&mut runtime, 64, 128, &[note_on(5, 42)]);

        assert!(runtime.voices[0].contains_note_id(4));
        assert!(!runtime.voices[0].contains_note_id(5));
    }

    #[test]
    fn steal_starts_pending_note_when_release_finishes_before_fade() {
        let mut source = choke_definition(1, Vec::new());
        source.layers[0].envelope = sonalloy_schema::definition::AdsrDefinition {
            attack_seconds: 0.0,
            decay_seconds: 0.0,
            sustain_level: 1.0,
            release_seconds: 0.001,
            attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
            decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
            release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
            decay_depth_db: 60.0,
            declick: true,
        };
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(&mut runtime, 64, 0, &[note_on(1, 60)]);
        let audio = process(
            &mut runtime,
            64,
            64,
            &[
                ProcessEvent {
                    sample_offset: 0,
                    kind: ProcessEventKind::NoteOff { note_id: 1 },
                },
                ProcessEvent {
                    sample_offset: 47,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 2,
                        note_number: 64,
                        velocity: 127,
                    },
                },
            ],
        );
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert!(audio[0][48..].iter().any(|sample| sample.abs() > 1.0e-6));
    }

    #[test]
    fn steal_starts_new_note_immediately_and_completes_the_drain_fade() {
        let mut source = choke_definition(1, Vec::new());
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        let _ = process(
            &mut runtime,
            64,
            64,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 64,
                    velocity: 127,
                },
            }],
        );
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert!(
            runtime
                .drain_voices
                .iter()
                .any(|voice| voice.state() == VoiceState::FadingOut)
        );
        let empty: [ProcessEvent; 0] = [];
        let _ = process(&mut runtime, 64, 128, &empty);
        let _ = process(&mut runtime, 64, 192, &empty);
        let _ = process(&mut runtime, 64, 256, &empty);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert!(
            runtime
                .drain_voices
                .iter()
                .all(|voice| voice.state() == VoiceState::Idle)
        );
    }

    #[test]
    fn note_off_releases_the_immediately_started_stolen_note() {
        let mut source = choke_definition(1, Vec::new());
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        let _ = process(
            &mut runtime,
            64,
            64,
            &[
                ProcessEvent {
                    sample_offset: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 2,
                        note_number: 64,
                        velocity: 127,
                    },
                },
                ProcessEvent {
                    sample_offset: 1,
                    kind: ProcessEventKind::NoteOff { note_id: 2 },
                },
            ],
        );
        let empty: [ProcessEvent; 0] = [];
        let _ = process(&mut runtime, 64, 128, &empty);
        let _ = process(&mut runtime, 64, 192, &empty);
        let _ = process(&mut runtime, 64, 256, &empty);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Releasing));
    }

    #[test]
    fn stolen_note_sustain_holds_until_pedal_release() {
        let mut source = choke_definition(1, Vec::new());
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        let _ = process(
            &mut runtime,
            64,
            64,
            &[
                ProcessEvent {
                    sample_offset: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 2,
                        note_number: 64,
                        velocity: 127,
                    },
                },
                ProcessEvent {
                    sample_offset: 1,
                    kind: ProcessEventKind::SustainPedal { down: true },
                },
                ProcessEvent {
                    sample_offset: 2,
                    kind: ProcessEventKind::NoteOff { note_id: 2 },
                },
            ],
        );
        let empty: [ProcessEvent; 0] = [];
        let _ = process(&mut runtime, 64, 128, &empty);
        let _ = process(&mut runtime, 64, 192, &empty);
        let _ = process(&mut runtime, 64, 256, &empty);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));

        let pedal_up = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::SustainPedal { down: false },
        }];
        let _ = process(&mut runtime, 64, 320, &pedal_up);
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Releasing));
    }

    #[test]
    fn reset_clears_active_voice_and_drain_pool() {
        let mut source = choke_definition(1, Vec::new());
        source.layers[0].envelope.attack_seconds = 0.0;
        source.layers[0].envelope.decay_seconds = 0.0;
        source.layers[0].envelope.sustain_level = 1.0;
        let mut runtime = runtime_with(&source);
        prepare(&mut runtime);
        let _ = process(
            &mut runtime,
            64,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        let _ = process(
            &mut runtime,
            64,
            64,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 64,
                    velocity: 127,
                },
            }],
        );
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        runtime.reset().expect("reset");
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Idle));
        assert!(
            runtime
                .drain_voices
                .iter()
                .all(|voice| voice.state() == VoiceState::Idle)
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn out_of_range_trigger_does_not_consume_a_voice() {
        let cases = [
            ("key", 64, 60, 72, 1, 127, Some((60, 127)), (59, 127), None),
            (
                "velocity",
                64,
                0,
                127,
                64,
                127,
                Some((60, 64)),
                (60, 63),
                None,
            ),
            (
                "note boundary",
                1,
                60,
                60,
                64,
                64,
                None,
                (59, 64),
                Some((60, 64)),
            ),
        ];

        for (
            name,
            frames,
            key_min,
            key_max,
            velocity_min,
            velocity_max,
            initial,
            invalid,
            boundary,
        ) in cases
        {
            let mut source = definition();
            source.performance = sonalloy_schema::definition::PerformanceDefinition::Polyphonic {
                polyphony: 1,
                voice_stealing:
                    sonalloy_schema::definition::VoiceStealingDefinition::QuietestReleasingThenOldest,
                choke_groups: Vec::new(),
                headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
            };
            source.layers[0].trigger.key_min = key_min;
            source.layers[0].trigger.key_max = key_max;
            source.layers[0].trigger.velocity_min = velocity_min;
            source.layers[0].trigger.velocity_max = velocity_max;
            let mut runtime = runtime_with(&source);
            prepare(&mut runtime);

            let frame_step = u64::try_from(frames).expect("frame count fits");
            let mut absolute_frame = 0;
            if let Some((note_number, velocity)) = initial {
                let _ = process(
                    &mut runtime,
                    frames,
                    absolute_frame,
                    &[ProcessEvent {
                        sample_offset: 0,
                        kind: ProcessEventKind::NoteOn {
                            note_id: 1,
                            note_number,
                            velocity,
                        },
                    }],
                );
                absolute_frame += frame_step;
            }
            let _ = process(
                &mut runtime,
                frames,
                absolute_frame,
                &[ProcessEvent {
                    sample_offset: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 2,
                        note_number: invalid.0,
                        velocity: invalid.1,
                    },
                }],
            );
            absolute_frame += frame_step;

            if let Some((note_number, velocity)) = boundary {
                assert_eq!(
                    runtime.voice_state(0),
                    Some(VoiceState::Idle),
                    "{name} mismatch before boundary trigger"
                );
                let _ = process(
                    &mut runtime,
                    frames,
                    absolute_frame,
                    &[ProcessEvent {
                        sample_offset: 0,
                        kind: ProcessEventKind::NoteOn {
                            note_id: 3,
                            note_number,
                            velocity,
                        },
                    }],
                );
            }
            assert_eq!(
                runtime.voice_state(0),
                Some(VoiceState::Active),
                "{name} mismatch after invalid trigger"
            );
        }
    }

    #[test]
    fn steal_fade_continues_parameter_lfo_and_envelope_processing() {
        let dynamic_definition = modulated_steal_definition();
        let mut static_definition = dynamic_definition.clone();
        static_definition.modulation = None;
        let mut dynamic = runtime_with(&dynamic_definition);
        let mut static_runtime = runtime_with(&static_definition);
        prepare(&mut dynamic);
        prepare(&mut static_runtime);
        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 127,
            },
        }];
        let _ = process(&mut dynamic, 256, 0, &first_note);
        let _ = process(&mut static_runtime, 256, 0, &first_note);
        let dynamic_gain = dynamic
            .compiled()
            .parameter_handle("layer.body.gain")
            .expect("body gain parameter");
        let static_gain = static_runtime
            .compiled()
            .parameter_handle("layer.body.gain")
            .expect("body gain parameter");
        let steal_events = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 67,
                    velocity: 110,
                },
            },
            ProcessEvent {
                sample_offset: 32,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision: dynamic.compiled().parameter_catalog_revision(),
                    parameter: dynamic_gain,
                    normalized: 1.0,
                },
            },
        ];
        let static_events = [
            ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 67,
                    velocity: 110,
                },
            },
            ProcessEvent {
                sample_offset: 32,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision: static_runtime.compiled().parameter_catalog_revision(),
                    parameter: static_gain,
                    normalized: 1.0,
                },
            },
        ];
        let dynamic_audio = process(&mut dynamic, 256, 256, &steal_events);
        let static_audio = process(&mut static_runtime, 256, 256, &static_events);
        assert_eq!(dynamic.voice_state(0), Some(VoiceState::Active));
        assert_eq!(static_runtime.voice_state(0), Some(VoiceState::Active));
        assert!(
            dynamic_audio
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            dynamic_audio[0][..240]
                .iter()
                .zip(&static_audio[0][..240])
                .any(|(dynamic, static_sample)| (dynamic - static_sample).abs() > 1.0e-5)
        );
    }

    #[test]
    fn steal_completion_inside_a_control_span_starts_the_pending_note() {
        let mut runtime = runtime_with(&modulated_steal_definition());
        prepare(&mut runtime);
        let _ = process(
            &mut runtime,
            256,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 1,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        let audio = process(
            &mut runtime,
            256,
            256,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 2,
                    note_number: 67,
                    velocity: 110,
                },
            }],
        );
        assert_eq!(runtime.voice_state(0), Some(VoiceState::Active));
        assert!(audio.iter().flatten().all(|sample| sample.is_finite()));
        assert!(audio[0][240..].iter().any(|sample| sample.abs() > 1.0e-6));
        assert!((audio[0][240] - audio[0][239]).abs() < 0.5);
    }

    #[test]
    fn oscillator_retrigger_and_phase_mode_contract() {
        let mut reset_runtime = phase_runtime(true);
        let mut continue_runtime = phase_runtime(false);
        prepare(&mut reset_runtime);
        prepare(&mut continue_runtime);
        let note_on = |note_id| {
            [ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id,
                    note_number: 60,
                    velocity: 127,
                },
            }]
        };
        let note_off = |note_id| {
            [ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOff { note_id },
            }]
        };
        let _ = process(&mut reset_runtime, 64, 0, &note_on(1));
        let _ = process(&mut continue_runtime, 64, 0, &note_on(1));
        let reset_audio = process(&mut reset_runtime, 257, 64, &note_on(2));
        let continue_audio = process(&mut continue_runtime, 257, 64, &note_on(2));
        assert_eq!(reset_runtime.voice_state(0), Some(VoiceState::Active));
        assert_eq!(continue_runtime.voice_state(0), Some(VoiceState::Active));
        // After the 5 ms (240-frame) drain fade finishes, Reset has restarted from phase 0
        // whereas FreeRun carried the stolen voice's phase forward.
        assert!(
            reset_audio[0][240..]
                .iter()
                .zip(&continue_audio[0][240..])
                .any(|(reset, continued)| (reset - continued).abs() > 1.0e-2),
            "FreeRun must carry phase across voice steal and differ from Reset"
        );

        let mut triangle = phase_runtime_with_waveform(
            true,
            sonalloy_schema::definition::OscillatorWaveform::Triangle,
        );
        prepare(&mut triangle);
        let first = process(&mut triangle, 64, 0, &note_on(3));
        let _ = process(&mut triangle, 64, 64, &note_off(3));
        assert_eq!(triangle.voice_state(0), Some(VoiceState::Idle));
        let second = process(&mut triangle, 64, 128, &note_on(4));
        for (first, second) in first[0].iter().zip(&second[0]) {
            assert_relative_eq!(*first, *second, epsilon = 1.0e-6);
        }

        let mut phase_continues = phase_runtime(false);
        prepare(&mut phase_continues);
        let first = process(&mut phase_continues, 64, 0, &note_on(5));
        let _ = process(&mut phase_continues, 64, 64, &note_off(5));
        let continued = process(&mut phase_continues, 64, 128, &note_on(6));
        assert!(
            continued[0]
                .iter()
                .zip(&first[0])
                .any(|(continued, first)| (continued - first).abs() > 1.0e-4)
        );
    }

    #[test]
    fn oscillator_full_reset_restarts_state() {
        let mut runtime = phase_runtime(false);
        prepare(&mut runtime);
        let note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 127,
            },
        }];
        let first = process(&mut runtime, 64, 0, &note);
        runtime.reset().expect("reset");
        let second = process(&mut runtime, 64, 0, &note);
        for (left, right) in first[0].iter().zip(&second[0]) {
            assert_relative_eq!(*left, *right, epsilon = 1.0e-6);
        }
    }

    #[test]
    fn triangle_voice_stealing_starts_from_the_compiled_phase() {
        let mut stolen = phase_runtime_with_waveform(
            true,
            sonalloy_schema::definition::OscillatorWaveform::Triangle,
        );
        let mut direct = phase_runtime_with_waveform(
            true,
            sonalloy_schema::definition::OscillatorWaveform::Triangle,
        );
        prepare(&mut stolen);
        prepare(&mut direct);
        let first_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 127,
            },
        }];
        let _ = process(&mut stolen, 64, 0, &first_note);

        let pending_note = [ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 2,
                note_number: 60,
                velocity: 127,
            },
        }];
        let stolen_audio = process(&mut stolen, 256, 64, &pending_note);
        let direct_audio = process(
            &mut direct,
            256,
            0,
            &[ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::NoteOn {
                    note_id: 3,
                    note_number: 60,
                    velocity: 127,
                },
            }],
        );
        assert_eq!(stolen.voice_state(0), Some(VoiceState::Active));
        for (stolen_sample, direct_sample) in
            stolen_audio[0][240..].iter().zip(&direct_audio[0][240..])
        {
            assert_relative_eq!(*stolen_sample, *direct_sample, epsilon = 1.0e-6);
        }
    }

    #[test]
    fn invalid_parameter_event_leaves_runtime_state_unchanged() {
        let instrument = compiled(2);
        let mut runtime = instrument.instantiate();
        runtime
            .prepare(ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid spec"))
            .expect("runtime preparation");
        runtime.activate().expect("runtime activation");
        let invalid = ProcessEvent {
            sample_offset: 8,
            kind: ProcessEventKind::ParameterChange {
                catalog_revision: instrument.parameter_catalog_revision(),
                parameter: ParameterHandle::new(instrument.parameters().len()),
                normalized: 0.5,
            },
        };
        let note_on = ProcessEvent {
            sample_offset: 0,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        };
        let mut left = [1.0_f32; 32];
        let mut right = [1.0_f32; 32];
        let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
        let error = runtime.process(ProcessBlock {
            frames: 32,
            context: sonalloy_runtime::process::ProcessContext {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: sonalloy_runtime::process::DEFAULT_TIME_SIGNATURE,
                transport_state: sonalloy_runtime::process::TransportState::Playing,
            },
            events: &[note_on, invalid],
            input: &[],
            output: &mut output,
        });
        assert_eq!(
            error,
            Err(ProcessError::ParameterHandleOutOfRange {
                handle: instrument.parameters().len(),
            })
        );
        assert_eq!(runtime.absolute_frame(), 0);
        assert!(
            (0..runtime.voice_count())
                .all(|index| runtime.voice_state(index) == Some(VoiceState::Idle))
        );
        assert!(left.iter().all(|sample| sample.abs() < f32::EPSILON));
        assert!(right.iter().all(|sample| sample.abs() < f32::EPSILON));
    }

    #[test]
    fn shared_parameter_state_advances_once_for_any_voice_count() {
        let mut one_voice = sonalloy_runtime::test_internal::RuntimeGeneration::new(compiled(1));
        let mut eight_voices = sonalloy_runtime::test_internal::RuntimeGeneration::new(compiled(8));
        let spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid spec");
        one_voice.prepare(spec).expect("one voice preparation");
        eight_voices.prepare(spec).expect("eight voice preparation");
        let parameter = one_voice.compiled().parameters()[0].id.clone();
        let one_handle = one_voice
            .compiled()
            .parameter_handle(&parameter)
            .expect("parameter handle");
        let eight_handle = eight_voices
            .compiled()
            .parameter_handle(&parameter)
            .expect("parameter handle");
        let one_revision = one_voice.compiled.parameter_catalog_revision();
        let eight_revision = eight_voices.compiled.parameter_catalog_revision();
        process_parameter_event(
            &mut one_voice,
            ProcessEventKind::ParameterChange {
                catalog_revision: one_revision,
                parameter: one_handle,
                normalized: 1.0,
            },
        );
        process_parameter_event(
            &mut eight_voices,
            ProcessEventKind::ParameterChange {
                catalog_revision: eight_revision,
                parameter: eight_handle,
                normalized: 1.0,
            },
        );
        let one_current = one_voice.parameter_states[one_handle.index()].span(0).0;
        let eight_current = eight_voices.parameter_states[eight_handle.index()]
            .span(0)
            .0;
        assert!((one_current - eight_current).abs() < f32::EPSILON);
    }
}

mod lifecycle_tests {
    use std::sync::Arc;

    use sonalloy_core::compiler::{CompileContext, compile_instrument};
    use sonalloy_runtime::InstrumentRuntime;
    use sonalloy_runtime::process::{
        DEFAULT_TIME_SIGNATURE, InstrumentProcessor, ProcessBlock, ProcessContext, ProcessEvent,
        ProcessSpec, TransportState,
    };

    use crate::support::definition;

    fn runtime() -> Arc<sonalloy_runtime::ir::CompiledInstrument> {
        compile_instrument(
            &definition(),
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec"),
            },
        )
        .instrument
        .expect("definition compiles")
    }

    #[test]
    fn publish_process_and_reclaim_take_do_not_allocate() {
        let compiled = runtime();
        let mut runtime = InstrumentRuntime::new(compiled);
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec");
        runtime.prepare(spec).expect("runtime prepares");
        runtime.activate().expect("runtime activates");
        let mut update = InstrumentRuntime::prepare_update(Arc::clone(runtime.compiled()), spec)
            .expect("update prepares");
        let allocations = crate::allocator::count_allocations(|| {
            runtime
                .publish_prepared(&mut update)
                .expect("update publishes");
        });
        assert_eq!(allocations, 0);

        let no_events: [ProcessEvent; 0] = [];
        let allocations = crate::allocator::count_allocations(|| {
            let mut left = [0.0_f32; 64];
            let mut right = [0.0_f32; 64];
            let mut output: [&mut [f32]; 2] = [&mut left, &mut right];
            runtime
                .process(ProcessBlock {
                    frames: 64,
                    context: ProcessContext {
                        absolute_frame: 0,
                        tempo_bpm: 120.0,
                        beat_position: 0.0,
                        bar_position: 0.0,
                        time_signature: DEFAULT_TIME_SIGNATURE,
                        transport_state: TransportState::Playing,
                    },
                    events: &no_events,
                    input: &[],
                    output: &mut output,
                })
                .expect("runtime processes");
        });
        assert_eq!(allocations, 0);

        runtime.reset().expect("runtime resets");
        let mut reclaimed = None;
        let allocations = crate::allocator::count_allocations(|| {
            reclaimed = runtime.take_reclaimable();
        });
        assert_eq!(allocations, 0);
        assert!(reclaimed.is_some());
        drop(reclaimed);
    }
}

mod limiter_true_peak {
    use sonalloy_core::{AudioAnalysisOptions, RenderedAudio, analyze_rendered_audio};
    use sonalloy_runtime::dsp::TRUE_PEAK_GROUP_DELAY_FRAMES;
    use sonalloy_runtime::ir::{CompiledLimiterParameters, CompiledLimiterProcessor};
    use sonalloy_runtime::test_internal::{LimiterRuntime, ValueSpan};
    use sonalloy_schema::parameter::ParameterHandle;

    const SAMPLE_RATE: u32 = 48_000;
    const LOOKAHEAD_FRAMES: usize = 120;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn compiled(true_peak: bool, hold_ms: f32) -> CompiledLimiterProcessor {
        let hold_frames = (hold_ms * SAMPLE_RATE as f32 / 1_000.0).round() as usize;
        CompiledLimiterProcessor {
            lookahead_frames: LOOKAHEAD_FRAMES,
            true_peak,
            latency_frames: LOOKAHEAD_FRAMES
                + if true_peak {
                    TRUE_PEAK_GROUP_DELAY_FRAMES
                } else {
                    0
                },
            hold_frames,
            release_fast_coeff: 0.999,
            release_slow_coeff: 0.999_9,
            program_coeff: 0.999_9,
            parameters: CompiledLimiterParameters {
                ceiling_db: ParameterHandle::new(0),
                input_gain_db: ParameterHandle::new(1),
            },
        }
    }

    fn process(runtime: &mut LimiterRuntime, left: &mut [f32], right: &mut [f32], ceiling_db: f32) {
        runtime
            .process(span(ceiling_db), span(0.0), left, right)
            .expect("limiter processes");
    }

    fn max_db_over_ceiling(ceiling_db: f32, channels: &[Vec<f32>; 2]) -> f32 {
        let audio = RenderedAudio {
            sample_rate: SAMPLE_RATE,
            channels: channels.to_vec(),
        };
        let analysis = analyze_rendered_audio(&audio, AudioAnalysisOptions::default())
            .expect("limited audio analyses");
        analysis
            .level
            .true_peak_dbtp
            .expect("limited tone has a true peak")
            - ceiling_db
    }

    fn sine(
        frames: usize,
        frequency: f64,
        amplitude: f32,
        sample_rate: f64,
        phase_offset: f64,
    ) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency * index as f64 / sample_rate;
                #[allow(clippy::cast_possible_truncation)]
                {
                    amplitude * (phase + phase_offset).sin() as f32
                }
            })
            .collect()
    }

    #[test]
    fn true_peak_detection_limits_inter_sample_overshoot() {
        let ceiling_db = -3.0_f32;
        let tone = sine(
            4_096,
            f64::from(SAMPLE_RATE) / 4.0,
            1.0,
            f64::from(SAMPLE_RATE),
            std::f64::consts::FRAC_PI_4,
        );
        let sample_peak = tone
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!((sample_peak - std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-5);
        let mut left = tone.clone();
        let mut right = tone;

        let mut runtime = LimiterRuntime::new(&compiled(true, 2.0));
        process(&mut runtime, &mut left, &mut right, ceiling_db);

        let overshoot = max_db_over_ceiling(ceiling_db, &[left, right]);
        assert!(
            overshoot <= 0.05,
            "true peak exceeded the ceiling by {overshoot} dB"
        );
    }
}

mod processor_compilation_tests {
    use sonalloy_core::compiler::{CompileContext, compile_instrument};
    use sonalloy_runtime::process::ProcessSpec;
    use sonalloy_schema::definition::{FlangerProcessorDefinition, ProcessorDefinition};

    use crate::support::definition;

    #[test]
    fn through_zero_reports_its_dry_delay_as_latency() {
        for (through_zero, expected) in [(false, 0_usize), (true, 96)] {
            let mut source = definition();
            source.global_processors.push(ProcessorDefinition::Flanger(
                FlangerProcessorDefinition {
                    id: "flange".to_owned(),
                    delay_ms: 2.0,
                    rate_hz: 0.2,
                    depth: 0.5,
                    feedback: 0.0,
                    width: 0.5,
                    through_zero,
                    mix: 0.5,
                },
            ));
            let compiled = compile_instrument(
                &source,
                &CompileContext {
                    definition_base_dir: ".".into(),
                    process_spec: ProcessSpec::new(48_000.0, 257, 0, 2)
                        .expect("valid process spec"),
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
}
