use std::sync::Arc;

use sonalloy_core::{
    CompileContext, MusicalTimeMap, OfflineRender, RenderError, RenderObservation, RenderRequest,
    RenderedAudio, compile_instrument, render_instrument, render_offline,
    render_offline_with_reset,
};
use sonalloy_runtime::audio::{PreparedAudio, PreparedAudioChannels, SampleMetadata};
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::process::{ProcessEventKind, ProcessSpec, ScheduledEvent};
use sonalloy_schema::definition::{
    CompressorProcessorDefinition, DynamicsDetectorDefinition, EnvelopeTransferProcessorDefinition,
    ExternalAudioChannels, ExternalAudioInputDefinition, FlangerProcessorDefinition,
    GateProcessorDefinition, InstrumentDefinition, LimiterProcessorDefinition, ProcessorDefinition,
    TransientShaperProcessorDefinition,
};

fn definition() -> InstrumentDefinition {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/basic-poly-synth.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("reference Definition exists"))
        .expect("reference Definition parses")
}

fn render_with_input(
    instrument: &Arc<CompiledInstrument>,
    request: RenderRequest,
    events: &[ScheduledEvent],
    musical_time_map: &MusicalTimeMap,
    external_audio: Option<&PreparedAudio>,
) -> Result<RenderedAudio, RenderError> {
    let render = OfflineRender {
        request,
        events,
        musical_time_map,
        external_audio,
    };
    render_offline(instrument, &render, &RenderObservation::default()).map(|output| output.audio)
}

fn external_definition(processor: ProcessorDefinition) -> InstrumentDefinition {
    let mut definition = definition();
    definition.external_audio = Some(ExternalAudioInputDefinition {
        channels: ExternalAudioChannels::Stereo,
    });
    definition.global_processors = vec![processor];
    definition
}

fn compiled(definition: &InstrumentDefinition) -> Arc<CompiledInstrument> {
    compiled_at(definition, 48_000.0, 257)
}

fn compiled_at(
    definition: &InstrumentDefinition,
    sample_rate: f64,
    block_size: usize,
) -> Arc<CompiledInstrument> {
    let result = compile_instrument(
        definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(sample_rate, block_size, 2, 2)
                .expect("valid process spec"),
        },
    );
    assert!(
        result
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity
                != sonalloy_schema::diagnostics::DiagnosticSeverity::Error),
        "{:?}",
        result.diagnostics
    );
    result.instrument.expect("external definition compiles")
}

fn audio(frames: usize, left: f32, right: f32) -> PreparedAudio {
    audio_at(48_000.0, frames, left, right)
}

fn audio_at(sample_rate: f64, frames: usize, left: f32, right: f32) -> PreparedAudio {
    PreparedAudio::new(
        sample_rate,
        SampleMetadata {
            source_sample_rate: match sample_rate {
                44_100.0 => 44_100,
                48_000.0 => 48_000,
                96_000.0 => 96_000,
                _ => panic!("test sample rate has no integer metadata mapping"),
            },
            source_channels: 2,
            bits_per_sample: Some(32),
            source_frames: frames,
        },
        PreparedAudioChannels::Stereo {
            left: vec![left; frames].into(),
            right: vec![right; frames].into(),
        },
    )
}

fn burst_audio(frames: usize, start: usize, length: usize) -> PreparedAudio {
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    left[start..start + length].fill(1.0);
    right[start..start + length].fill(1.0);
    PreparedAudio {
        sample_rate: 48_000.0,
        frames,
        source_metadata: SampleMetadata {
            source_sample_rate: 48_000,
            source_channels: 2,
            bits_per_sample: Some(32),
            source_frames: frames,
        },
        channels: PreparedAudioChannels::Stereo {
            left: left.into(),
            right: right.into(),
        },
    }
}

fn pulse_audio(frames: usize, frame: usize) -> PreparedAudio {
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    left[frame] = 1.0;
    right[frame] = 1.0;
    PreparedAudio::new(
        48_000.0,
        SampleMetadata {
            source_sample_rate: 48_000,
            source_channels: 2,
            bits_per_sample: Some(32),
            source_frames: frames,
        },
        PreparedAudioChannels::Stereo {
            left: left.into(),
            right: right.into(),
        },
    )
}

fn request(frames: u64) -> RenderRequest {
    request_at(48_000.0, 257, frames)
}

fn request_at(sample_rate: f64, block_size: usize, frames: u64) -> RenderRequest {
    RenderRequest {
        sample_rate,
        block_size,
        duration_frames: frames,
        tail_frames: 0,
    }
}

fn events() -> [ScheduledEvent; 2] {
    [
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
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
    ]
}

#[test]
fn external_input_contract_is_strict_at_compile_and_render_boundaries() {
    let processor = ProcessorDefinition::EnvelopeTransfer(EnvelopeTransferProcessorDefinition {
        id: "transfer".to_owned(),
        attack_ms: 2.0,
        release_ms: 120.0,
        input_gain_db: 0.0,
        floor_db: -72.0,
        mix: 1.0,
        detection_mode: sonalloy_schema::definition::EnvelopeDetectionMode::Peak,
        rms_window_ms: 10.0,
        curve: 1.0,
    });
    let definition = external_definition(processor);
    let mismatch = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    );
    assert!(mismatch.instrument.is_none());

    let instrument = compiled(&definition);
    assert_eq!(instrument.required_input_channels(), 2);
    let mut runtime = instrument.instantiate();
    assert_eq!(
        runtime.prepare(ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec")),
        Err(
            sonalloy_runtime::process::ProcessError::InputChannelRequirementMismatch {
                compiled: 2,
                requested: 0,
            }
        )
    );
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    assert_eq!(
        render_with_input(&instrument, request(256), &events(), &time_map, None,),
        Err(RenderError::ExternalInputMissing)
    );
    let mut wrong_rate = audio(256, 1.0, 1.0);
    wrong_rate.sample_rate = 44_100.0;
    assert_eq!(
        render_with_input(
            &instrument,
            request(256),
            &events(),
            &time_map,
            Some(&wrong_rate),
        ),
        Err(RenderError::ExternalInputSampleRateMismatch)
    );
    let rendered = render_with_input(
        &instrument,
        request(256),
        &events(),
        &time_map,
        Some(&audio(1, 1.0, -1.0)),
    )
    .expect("short external input is padded by the offline adapter");
    assert_eq!(rendered.frames(), 256);
    assert!(
        rendered
            .channels
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
}

#[test]
fn external_cross_synthesis_processors_are_finite_and_resettable() {
    let processors = [
        ProcessorDefinition::Vocoder(sonalloy_schema::definition::VocoderProcessorDefinition {
            id: "vocoder".to_owned(),
            attack_ms: 8.0,
            release_ms: 80.0,
            modulator_gain_db: 0.0,
            output_gain_db: 0.0,
            unvoiced_mix: 0.25,
            mix: 1.0,
        }),
        ProcessorDefinition::SpectralMorph(
            sonalloy_schema::definition::SpectralMorphProcessorDefinition {
                id: "morph".to_owned(),
                morph: 0.75,
                output_gain_db: 0.0,
            },
        ),
    ];
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    for processor in processors {
        let instrument = compiled(&external_definition(processor));
        let external = audio(1_500, 0.5, -0.25);
        let (first, second) = render_offline_with_reset(
            &instrument,
            &OfflineRender {
                request: request(1_500),
                events: &events(),
                musical_time_map: &time_map,
                external_audio: Some(&external),
            },
        )
        .expect("cross synthesis render succeeds");
        assert!(
            first
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert_eq!(first, second);
    }
}

#[test]
fn spectral_morph_zero_preserves_startup_latency_and_carrier_identity() {
    let carrier_definition = definition();
    let definition = external_definition(ProcessorDefinition::SpectralMorph(
        sonalloy_schema::definition::SpectralMorphProcessorDefinition {
            id: "morph".to_owned(),
            morph: 0.0,
            output_gain_db: 0.0,
        },
    ));
    let carrier = compile_instrument(
        &carrier_definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("carrier definition compiles");
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    let baseline =
        render_instrument(&carrier, request(4_096), &events()).expect("carrier render succeeds");
    let external = audio(4_096, 0.0, 0.0);

    for block_size in [32, 64, 128, 257] {
        let instrument = compiled_at(&definition, 48_000.0, block_size);
        let rendered = render_with_input(
            &instrument,
            request_at(48_000.0, block_size, 4_096),
            &events(),
            &time_map,
            Some(&external),
        )
        .expect("spectral morph render succeeds");
        assert!(
            rendered
                .channels
                .iter()
                .all(|channel| channel[..1_024].iter().all(|sample| sample.abs() <= 1.0e-7))
        );
        let maximum_difference = rendered.channels[0][1_024..]
            .iter()
            .zip(&baseline.channels[0][..3_072])
            .chain(
                rendered.channels[1][1_024..]
                    .iter()
                    .zip(&baseline.channels[1][..3_072]),
            )
            .map(|(actual, expected)| (actual - expected).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            maximum_difference <= 1.0e-5,
            "block size {block_size} changed startup identity by {maximum_difference}"
        );
    }
}

#[test]
fn external_consumer_alignment_follows_preceding_fixed_latency() {
    let compressor = || {
        ProcessorDefinition::Compressor(
            sonalloy_schema::definition::CompressorProcessorDefinition {
                id: "duck".to_owned(),
                threshold_db: -60.0,
                ratio: 20.0,
                attack_ms: 0.1,
                release_ms: 500.0,
                knee_db: 0.0,
                makeup_gain_db: 0.0,
                mix: 1.0,
                detector: sonalloy_schema::definition::DynamicsDetectorDefinition::ExternalAudio,
                detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Peak,
                rms_window_ms: 10.0,
                sidechain_hpf_hz: 0.0,
                stereo_link: 1.0,
                auto_release: true,
            },
        )
    };
    let cases = [
        (
            vec![
                ProcessorDefinition::Flanger(
                    sonalloy_schema::definition::FlangerProcessorDefinition {
                        id: "flange".to_owned(),
                        delay_ms: 2.0,
                        rate_hz: 0.1,
                        depth: 0.0,
                        feedback: 0.0,
                        width: 0.0,
                        through_zero: true,
                        mix: 0.0,
                    },
                ),
                compressor(),
            ],
            96,
        ),
        (
            vec![
                ProcessorDefinition::SpectralMorph(
                    sonalloy_schema::definition::SpectralMorphProcessorDefinition {
                        id: "morph".to_owned(),
                        morph: 0.0,
                        output_gain_db: 0.0,
                    },
                ),
                compressor(),
            ],
            1_024,
        ),
    ];
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    let silent_input = audio(2_048, 0.0, 0.0);
    let pulse_input = pulse_audio(2_048, 200);

    for (processors, delay_frames) in cases {
        let mut definition = definition();
        definition.external_audio = Some(ExternalAudioInputDefinition {
            channels: ExternalAudioChannels::Stereo,
        });
        definition.global_processors = processors;
        let instrument = compiled(&definition);
        let baseline = render_with_input(
            &instrument,
            request(2_048),
            &events(),
            &time_map,
            Some(&silent_input),
        )
        .expect("silent external render succeeds");
        let pulsed = render_with_input(
            &instrument,
            request(2_048),
            &events(),
            &time_map,
            Some(&pulse_input),
        )
        .expect("pulsed external render succeeds");
        let onset = 200 + delay_frames;
        let early_difference = baseline.channels[0][200..onset]
            .iter()
            .zip(&pulsed.channels[0][200..onset])
            .map(|(baseline, pulsed)| (baseline - pulsed).abs())
            .fold(0.0_f32, f32::max);
        let late_difference = baseline.channels[0][onset..onset + 256]
            .iter()
            .zip(&pulsed.channels[0][onset..onset + 256])
            .map(|(baseline, pulsed)| (baseline - pulsed).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            early_difference <= 1.0e-7,
            "alignment reacted before {onset}"
        );
        assert!(
            late_difference > 1.0e-6,
            "alignment did not react at {onset}"
        );
    }
}

#[test]
fn supplied_external_audio_is_rejected_when_the_definition_does_not_use_it() {
    let definition = definition();
    let instrument = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: ".".into(),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        },
    )
    .instrument
    .expect("reference definition compiles");
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    assert_eq!(
        render_with_input(
            &instrument,
            request(1),
            &[],
            &time_map,
            Some(&audio(1, 0.0, 0.0)),
        ),
        Err(RenderError::ExternalInputUnused)
    );
}

#[test]
fn external_render_is_finite_across_sample_rates_and_block_sizes() {
    let definition = external_definition(ProcessorDefinition::EnvelopeTransfer(
        EnvelopeTransferProcessorDefinition {
            id: "transfer".to_owned(),
            attack_ms: 2.0,
            release_ms: 120.0,
            input_gain_db: 0.0,
            floor_db: -72.0,
            mix: 1.0,
            detection_mode: sonalloy_schema::definition::EnvelopeDetectionMode::Peak,
            rms_window_ms: 10.0,
            curve: 1.0,
        },
    ));
    let events = events();
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    for (sample_rate, frames) in [(44_100.0, 4_410), (48_000.0, 4_800), (96_000.0, 9_600)] {
        let mut reference: Option<Vec<Vec<f32>>> = None;
        for block_size in [32, 64, 257, 1_024] {
            let instrument = compiled_at(&definition, sample_rate, block_size);
            let rendered = render_with_input(
                &instrument,
                request_at(sample_rate, block_size, frames as u64),
                &events,
                &time_map,
                Some(&audio_at(sample_rate, frames, 0.5, -0.25)),
            )
            .expect("external render succeeds across the matrix");
            assert!(
                rendered
                    .channels
                    .iter()
                    .flatten()
                    .all(|sample| sample.is_finite()),
                "non-finite output at {sample_rate} Hz and block size {block_size}"
            );
            assert!(
                rendered
                    .channels
                    .iter()
                    .flatten()
                    .any(|sample| sample.abs() > 1.0e-4),
                "silent output at {sample_rate} Hz and block size {block_size}"
            );
            if let Some(expected) = &reference {
                for (expected_channel, actual_channel) in expected.iter().zip(&rendered.channels) {
                    let max_diff = expected_channel
                        .iter()
                        .zip(actual_channel)
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0_f32, f32::max);
                    assert!(
                        max_diff < 1.0e-5,
                        "block size {block_size} at {sample_rate} Hz diverged by {max_diff}"
                    );
                }
            } else {
                reference = Some(rendered.channels);
            }
        }
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn dynamics_chain_with_external_audio_is_block_size_independent() {
    let mut definition = definition();
    definition.external_audio = Some(ExternalAudioInputDefinition {
        channels: ExternalAudioChannels::Stereo,
    });
    definition.voice_processors.extend([
        ProcessorDefinition::Gate(GateProcessorDefinition {
            id: "voice_gate".to_owned(),
            threshold_db: -45.0,
            hysteresis_db: 2.0,
            attack_ms: 1.0,
            hold_ms: 20.0,
            release_ms: 120.0,
            range_db: -18.0,
            detector: DynamicsDetectorDefinition::SelfSignal,
            lookahead_ms: 2.0,
        }),
        ProcessorDefinition::TransientShaper(TransientShaperProcessorDefinition {
            id: "shape".to_owned(),
            attack: 0.6,
            sustain: -0.4,
            mix: 0.8,
        }),
        ProcessorDefinition::Compressor(CompressorProcessorDefinition {
            id: "voice_glue".to_owned(),
            threshold_db: -24.0,
            ratio: 4.0,
            attack_ms: 8.0,
            release_ms: 160.0,
            knee_db: 6.0,
            makeup_gain_db: 1.5,
            mix: 1.0,
            detector: DynamicsDetectorDefinition::SelfSignal,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::PeakRms,
            rms_window_ms: 15.0,
            sidechain_hpf_hz: 90.0,
            stereo_link: 0.75,
            auto_release: true,
        }),
        ProcessorDefinition::Limiter(LimiterProcessorDefinition {
            id: "voice_ceiling".to_owned(),
            ceiling_db: -2.0,
            release_ms: 60.0,
            input_gain_db: 1.0,
            lookahead_ms: 2.5,
            true_peak: true,
            hold_ms: 2.0,
        }),
    ]);
    definition.global_processors = vec![
        ProcessorDefinition::Compressor(CompressorProcessorDefinition {
            id: "duck".to_owned(),
            threshold_db: -30.0,
            ratio: 8.0,
            attack_ms: 4.0,
            release_ms: 220.0,
            knee_db: 3.0,
            makeup_gain_db: 0.0,
            mix: 1.0,
            detector: DynamicsDetectorDefinition::ExternalAudio,
            detection_mode: sonalloy_schema::definition::CompressorDetectionMode::Rms,
            rms_window_ms: 8.0,
            sidechain_hpf_hz: 0.0,
            stereo_link: 1.0,
            auto_release: true,
        }),
        ProcessorDefinition::EnvelopeTransfer(EnvelopeTransferProcessorDefinition {
            id: "transfer".to_owned(),
            attack_ms: 3.0,
            release_ms: 90.0,
            input_gain_db: 6.0,
            floor_db: -24.0,
            mix: 0.5,
            detection_mode: sonalloy_schema::definition::EnvelopeDetectionMode::Rms,
            rms_window_ms: 12.0,
            curve: 1.5,
        }),
    ];

    let frames = 4_096_usize;
    let external = audio(frames, 0.4, -0.3);
    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    let reference = render_with_input(
        &compiled_at(&definition, 48_000.0, 64),
        request_at(48_000.0, 64, frames as u64),
        &events(),
        &time_map,
        Some(&external),
    )
    .expect("dynamics chain renders");

    for block_size in [257, 1_024] {
        let rendered = render_with_input(
            &compiled_at(&definition, 48_000.0, block_size),
            request_at(48_000.0, block_size, frames as u64),
            &events(),
            &time_map,
            Some(&external),
        )
        .expect("dynamics chain renders");
        for (index, (reference, candidate)) in reference
            .channels
            .iter()
            .flatten()
            .zip(rendered.channels.iter().flatten())
            .enumerate()
        {
            assert!(
                (reference - candidate).abs() < 1.0e-6,
                "block size {block_size} differs at {index}"
            );
        }
    }
}

#[test]
fn lookahead_gate_keeps_the_carrier_timeline_aligned_with_the_external_pulse() {
    let flanger = || {
        ProcessorDefinition::Flanger(FlangerProcessorDefinition {
            id: "flange".to_owned(),
            delay_ms: 2.0,
            rate_hz: 0.1,
            depth: 0.0,
            feedback: 0.0,
            width: 0.0,
            through_zero: true,
            mix: 0.0,
        })
    };
    let gate = |lookahead_ms: f32, range_db: f32| {
        ProcessorDefinition::Gate(GateProcessorDefinition {
            id: "key".to_owned(),
            threshold_db: -30.0,
            hysteresis_db: 0.0,
            attack_ms: 0.1,
            hold_ms: 10.0,
            release_ms: 100.0,
            range_db,
            detector: DynamicsDetectorDefinition::ExternalAudio,
            lookahead_ms,
        })
    };
    let events = [
        ScheduledEvent {
            absolute_frame: 200,
            kind: ProcessEventKind::NoteOn {
                note_id: 1,
                note_number: 60,
                velocity: 100,
            },
        },
        ScheduledEvent {
            absolute_frame: 1_200,
            kind: ProcessEventKind::NoteOff { note_id: 1 },
        },
    ];
    let frames = 2_048_usize;
    let latency = 96_usize;

    let time_map = sonalloy_core::MusicalTimeMap::constant(120.0).expect("tempo map");
    let pulse = burst_audio(frames, 200, 32);
    let silent = audio(frames, 0.0, 0.0);
    let render = |lookahead_ms: f32, range_db: f32, input: &PreparedAudio| {
        let mut definition = definition();
        definition.external_audio = Some(ExternalAudioInputDefinition {
            channels: ExternalAudioChannels::Stereo,
        });
        definition.global_processors = vec![flanger(), gate(lookahead_ms, range_db)];
        render_with_input(
            &compiled(&definition),
            request(frames as u64),
            &events,
            &time_map,
            Some(input),
        )
        .expect("keyed render succeeds")
    };
    let reference = render(0.0, 0.0, &silent);
    let keyed = render(2.0, -96.0, &pulse);
    let direct = render(0.0, -96.0, &pulse);
    for frame in 392..1_288 {
        let expected = reference.channels[0][frame - latency];
        let actual = keyed.channels[0][frame];
        assert!(
            (actual - expected).abs() < 1.0e-6,
            "lookahead gate moved the carrier at {frame}: {actual} != {expected}"
        );
    }
    assert!(
        (keyed.channels[0][392] - reference.channels[0][296]).abs() < 1.0e-7,
        "lookahead gate attenuated the carrier head"
    );

    let head = reference.channels[0][300].abs();
    assert!(head > 1.0e-3);
    assert!(
        direct.channels[0][300].abs() < head * 0.05,
        "direct gate kept the carrier head"
    );
}
