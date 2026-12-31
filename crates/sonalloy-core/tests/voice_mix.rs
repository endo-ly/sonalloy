use std::path::PathBuf;
use std::sync::Arc;

use approx::assert_relative_eq;
use sonalloy_core::{
    CompileContext, MusicalTimeChange, MusicalTimeMap, OfflineRender, RenderObservation,
    RenderRequest, compile_instrument, render_instrument, render_offline,
};
use sonalloy_runtime::process::{DEFAULT_TIME_SIGNATURE, ScheduledEvent};
use sonalloy_runtime::trace::{TraceReport, TraceRequest, TraceTargets};
use sonalloy_schema::definition::{
    AdsrCurve, AdsrDefinition, AnalogDriftDefinition, FilterProcessorDefinition,
    GeneratorDefinition, HardSyncDefinition, InstrumentDefinition, LfoDefinition, LfoPhaseMode,
    LfoWaveform, ModEnvelopeDefinition, ModulationCurve, ModulationDefinition,
    ModulationDepthDefinition, ModulationRateDefinition, ModulationRateUnit,
    ModulationRouteDefinition, ModulationSourceDefinition, OscillatorWaveform,
    PerformanceDefinition, PhaseMode, PolyphonyHeadroomMode, ProcessorDefinition,
    VoiceStealingDefinition,
};
use sonalloy_schema::parameter::ModulationUnit;

#[path = "common/trace.rs"]
mod trace;
use trace::render_breakdown;

fn base_definition() -> InstrumentDefinition {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/instruments/basic-poly-synth.json");
    let mut definition: InstrumentDefinition =
        serde_json::from_str(&std::fs::read_to_string(path).expect("reference Definition exists"))
            .expect("reference Definition parses");
    definition.layers[0].gain_db = 0.0;
    definition.layers[0].pan = 0.0;
    definition.layers[0].envelope = envelope(0.002, 0.05, 0.8, 0.2);
    definition.layers[0].processors.clear();
    definition.voice_processors.clear();
    definition.global_processors.clear();
    definition.modulation = None;
    definition.analog_drift = None;
    definition
}

fn envelope(attack: f32, decay: f32, sustain: f32, release: f32) -> AdsrDefinition {
    AdsrDefinition {
        attack_seconds: attack,
        decay_seconds: decay,
        sustain_level: sustain,
        release_seconds: release,
        attack_curve: AdsrCurve::Logarithmic,
        decay_curve: AdsrCurve::Exponential,
        release_curve: AdsrCurve::Exponential,
        decay_depth_db: 60.0,
        declick: true,
    }
}

fn polyphonic(polyphony: u16) -> PerformanceDefinition {
    PerformanceDefinition::Polyphonic {
        polyphony,
        voice_stealing: VoiceStealingDefinition::QuietestReleasingThenOldest,
        choke_groups: Vec::new(),
        headroom: PolyphonyHeadroomMode::Auto,
    }
}

fn compile(
    definition: &InstrumentDefinition,
    block_size: usize,
) -> Arc<sonalloy_runtime::ir::CompiledInstrument> {
    let result = compile_instrument(
        definition,
        &CompileContext {
            definition_base_dir: PathBuf::from("."),
            process_spec: sonalloy_runtime::process::ProcessSpec::new(48_000.0, block_size, 0, 2)
                .expect("valid spec"),
        },
    );
    assert!(
        result
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity
                != sonalloy_schema::diagnostics::DiagnosticSeverity::Error),
        "compile diagnostics: {:?}",
        result.diagnostics
    );
    result.instrument.expect("definition compiles")
}

fn render(
    definition: &InstrumentDefinition,
    block_size: usize,
    duration_frames: usize,
    events: &[ScheduledEvent],
) -> sonalloy_core::RenderedAudio {
    render_instrument(
        &compile(definition, block_size),
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames: duration_frames as u64,
            tail_frames: 0,
        },
        events,
    )
    .expect("render succeeds")
}

fn note_on(frame: u64, note_id: u64, note_number: u8, velocity: u8) -> ScheduledEvent {
    ScheduledEvent {
        absolute_frame: frame,
        kind: sonalloy_runtime::process::ProcessEventKind::NoteOn {
            note_id,
            note_number,
            velocity,
        },
    }
}

fn frequency_energy(samples: &[f32], frequency_hz: f64) -> f64 {
    let mut real = 0.0_f64;
    let mut imaginary = 0.0_f64;
    for (index, sample) in samples.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
        real += f64::from(*sample) * phase.cos();
        imaginary -= f64::from(*sample) * phase.sin();
    }
    real.mul_add(real, imaginary * imaginary)
}

fn max_adjacent_delta(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|window| (window[1] - window[0]).abs())
        .fold(0.0, f32::max)
}

fn fundamental_frequency(samples: &[f32]) -> f32 {
    let min_lag = 24;
    let max_lag = 960;
    let mut best_lag = min_lag;
    let mut best_correlation = f64::MIN;
    for lag in min_lag..=max_lag {
        let correlation = samples[..samples.len() - lag]
            .iter()
            .zip(&samples[lag..])
            .map(|(left, right)| f64::from(*left) * f64::from(*right))
            .sum::<f64>();
        if correlation > best_correlation {
            best_correlation = correlation;
            best_lag = lag;
        }
    }
    #[allow(clippy::cast_precision_loss)]
    {
        48_000.0 / best_lag as f32
    }
}

#[test]
fn monophonic_retrigger_preserves_filter_state_without_click() {
    let mut definition = base_definition();
    definition.performance = PerformanceDefinition::Monophonic {
        legato: false,
        portamento: None,
    };
    definition.voice_processors = vec![ProcessorDefinition::Filter(FilterProcessorDefinition {
        id: "tone".to_owned(),
        mode: sonalloy_schema::definition::FilterModeDefinition::LowPass,
        cutoff_hz: 800.0,
        resonance: 0.9,
    })];
    let audio = render(
        &definition,
        64,
        9_600,
        &[note_on(0, 1, 45, 110), note_on(4_800, 2, 45, 110)],
    );
    let steady = max_adjacent_delta(&audio.channels[0][4_000..4_100]);
    let boundary = max_adjacent_delta(&audio.channels[0][4_790..4_850]);
    assert!(
        boundary < steady * 8.0 + 0.01,
        "steady {steady} boundary {boundary}"
    );
    assert!(
        audio.channels[0][4_800..]
            .iter()
            .any(|sample| sample.abs() > 0.01)
    );
}

#[test]
fn voice_stealing_zero_latency_parallel_raised_cosine_crossfade() {
    let mut definition = base_definition();
    definition.performance = polyphonic(1);
    let GeneratorDefinition::Oscillator(oscillator) = &mut definition.layers[0].generator else {
        panic!("reference generator must be an oscillator");
    };
    oscillator.waveform = OscillatorWaveform::Sine;
    oscillator.phase_mode = PhaseMode::Reset;
    let audio = render(
        &definition,
        32,
        2_000,
        &[note_on(0, 1, 48, 110), note_on(800, 2, 60, 110)],
    );
    let onset = frequency_energy(&audio.channels[0][800..1_167], 261.63);
    let steady = frequency_energy(&audio.channels[0][1_200..1_567], 261.63);
    assert!(onset > steady * 0.5, "onset {onset} steady {steady}");

    let fading = frequency_energy(&audio.channels[0][800..1_167], 130.81);
    let settled = frequency_energy(&audio.channels[0][1_200..1_567], 130.81);
    assert!(
        fading > settled * 100.0,
        "fading {fading} settled {settled}"
    );
    let boundary = max_adjacent_delta(&audio.channels[0][795..805]);
    assert!(boundary < 0.05, "boundary delta {boundary}");
}

#[test]
fn legato_transition_smooths_velocity_modulated_gain() {
    let mut definition = base_definition();
    definition.performance = PerformanceDefinition::Monophonic {
        legato: true,
        portamento: None,
    };
    definition.modulation = Some(ModulationDefinition {
        sources: Vec::new(),
        routes: vec![ModulationRouteDefinition {
            source: "velocity".to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 18.0,
                unit: ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let compiled = compile(&definition, 64);
    let gain = compiled
        .parameter_handle("layer.body.gain")
        .expect("gain handle");
    let (_, report) = render_breakdown(
        &compiled,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 64,
            duration_frames: 6_000,
            tail_frames: 0,
        },
        &[note_on(0, 1, 60, 127), note_on(4_800, 2, 67, 1)],
        vec![gain],
        1,
    )
    .expect("legato render succeeds");
    let observations = &report.parameters[0].observations;
    let at = |frame: u64| {
        observations
            .iter()
            .find(|observation| observation.frame == frame && observation.voice.is_some())
            .expect("observation")
            .final_value
    };
    let before = at(4_799);
    let after = at(4_800);
    assert!((before - after).abs() < 1.0e-4, "{before} -> {after}");
    let target = at(5_280);
    assert!(
        (target - at(4_800)).abs() > 3.0,
        "gain did not follow velocity: {target}"
    );
    for frame in 4_800..5_280 {
        let step = (at(frame + 1) - at(frame)).abs();
        assert!(step < 0.2, "gain jumped {step} dB at {frame}");
    }
    assert!((target - at(5_300)).abs() < 0.2);
}

#[test]
fn lfo_free_run_is_continuous_across_notes_and_block_sizes() {
    let mut definition = base_definition();
    definition.performance = polyphonic(2);
    definition.modulation = Some(ModulationDefinition {
        sources: vec![ModulationSourceDefinition::Lfo(LfoDefinition {
            id: "free".to_owned(),
            waveform: LfoWaveform::Sine,
            rate: ModulationRateDefinition {
                value: 2.0,
                unit: ModulationRateUnit::PerSecond,
            },
            phase: 0.0,
            phase_mode: LfoPhaseMode::FreeRun,
        })],
        routes: vec![ModulationRouteDefinition {
            source: "free".to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 6.0,
                unit: ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let events = [note_on(0, 1, 60, 100), note_on(2_400, 2, 67, 100)];
    let reference = render(&definition, 16, 5_000, &events);
    for block_size in [1, 7, 17, 32, 64, 256] {
        let candidate = render(&definition, block_size, 5_000, &events);
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
    }

    let unaligned_events = [note_on(5, 1, 60, 100), note_on(2_413, 2, 67, 100)];
    let unaligned_reference = render(&definition, 64, 5_000, &unaligned_events);
    for block_size in [1, 7, 17, 256] {
        let candidate = render(&definition, block_size, 5_000, &unaligned_events);
        for (expected, actual) in unaligned_reference.channels[0]
            .iter()
            .zip(&candidate.channels[0])
        {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
    }

    let compiled = compile(&definition, 64);
    let gain = compiled
        .parameter_handle("layer.body.gain")
        .expect("gain handle");
    let (_, report) = render_breakdown(
        &compiled,
        RenderRequest {
            sample_rate: 48_000.0,
            block_size: 64,
            duration_frames: 3_200,
            tail_frames: 0,
        },
        &events,
        vec![gain],
        1,
    )
    .expect("free-run render succeeds");
    let mut raw = Vec::new();
    for observation in &report.parameters[0].observations {
        if observation.frame == 3_000 && observation.voice.is_some() {
            raw.push(observation.routes[0].raw);
        }
    }
    assert_eq!(raw.len(), 2, "both voices must be observed");
    assert_relative_eq!(raw[0], raw[1], epsilon = 1.0e-6);
    let phase = 2.0 * 3_000.0 / 48_000.0;
    assert_relative_eq!(
        raw[0],
        (std::f32::consts::TAU * phase).sin(),
        epsilon = 1.0e-4
    );
}

#[test]
fn lfo_free_run_per_beat_follows_mid_quantum_tempo_changes_and_triangle_vertices() {
    let mut definition = base_definition();
    definition.performance = polyphonic(1);
    definition.modulation = Some(ModulationDefinition {
        sources: vec![ModulationSourceDefinition::Lfo(LfoDefinition {
            id: "free_tri".to_owned(),
            waveform: LfoWaveform::Triangle,
            rate: ModulationRateDefinition {
                value: 6.0,
                unit: ModulationRateUnit::PerBeat,
            },
            phase: 0.0,
            phase_mode: LfoPhaseMode::FreeRun,
        })],
        routes: vec![ModulationRouteDefinition {
            source: "free_tri".to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 6.0,
                unit: ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    let change = |absolute_frame, tempo_bpm| MusicalTimeChange {
        absolute_frame,
        tempo_bpm,
        time_signature: DEFAULT_TIME_SIGNATURE,
    };
    let time_map = MusicalTimeMap::new(vec![
        change(0, 120.0),
        change(1_010, 240.0),
        change(2_017, 90.0),
    ])
    .expect("valid tempo map");
    let events = [note_on(0, 1, 60, 100)];
    let offline = |block_size, observation| {
        let compiled = compile(&definition, block_size);
        render_offline(
            &compiled,
            &OfflineRender {
                request: RenderRequest {
                    sample_rate: 48_000.0,
                    block_size,
                    duration_frames: 3_500,
                    tail_frames: 0,
                },
                events: &events,
                musical_time_map: &time_map,
                external_audio: None,
            },
            &observation,
        )
        .expect("free-run render succeeds")
    };
    let reference = offline(64, RenderObservation::default()).audio;
    for block_size in [1, 7, 17, 32, 256] {
        let candidate = offline(block_size, RenderObservation::default()).audio;
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-5);
        }
    }

    let gain = compile(&definition, 64)
        .parameter_handle("layer.body.gain")
        .expect("gain handle");
    let trace_obs = RenderObservation {
        trace: Some(TraceRequest {
            targets: TraceTargets::Breakdown(vec![gain]),
            every_frames: 1,
            start_frame: 0,
        }),
        layer_stems: false,
    };
    let Some(TraceReport::Breakdown(report)) = offline(64, trace_obs).trace else {
        panic!("a breakdown was requested");
    };
    let raw_at = |frame: u64| {
        report.parameters[0]
            .observations
            .iter()
            .find(|obs| obs.frame == frame && obs.voice.is_some())
            .expect("observed voice frame")
            .routes[0]
            .raw
    };
    let tri = |phase: f64| {
        #[allow(clippy::cast_possible_truncation)]
        let phase = phase.rem_euclid(1.0) as f32;
        1.0 - 4.0 * (phase - 0.5).abs()
    };
    let p1 = 12.0 * 1_010.0 / 48_000.0;
    let p2 = p1 + 24.0 * (2_017.0 - 1_010.0) / 48_000.0;
    let p3 = p2 + 9.0 * (3_000.0 - 2_017.0) / 48_000.0;
    assert_relative_eq!(raw_at(1_010), tri(p1), epsilon = 1.0e-4);
    assert_relative_eq!(raw_at(2_017), tri(p2), epsilon = 1.0e-4);
    assert_relative_eq!(raw_at(3_000), tri(p3), epsilon = 1.0e-4);
    assert_relative_eq!(raw_at(1_505), 1.0, epsilon = 1.0e-4);
    assert_relative_eq!(raw_at(3_319), -1.0, epsilon = 1.0e-3);
}

#[test]
fn curved_envelope_source_is_block_size_independent() {
    let mut definition = base_definition();
    definition.layers[0].gain_db = -24.0;
    definition.modulation = Some(ModulationDefinition {
        sources: vec![ModulationSourceDefinition::Envelope(
            ModEnvelopeDefinition {
                id: "snap".to_owned(),
                attack_seconds: 0.001,
                decay_seconds: 0.012,
                sustain_level: 0.3,
                release_seconds: 0.012,
                attack_curve: AdsrCurve::Logarithmic,
                decay_curve: AdsrCurve::Exponential,
                release_curve: AdsrCurve::Exponential,
                decay_depth_db: 60.0,
                declick: true,
            },
        )],
        routes: vec![ModulationRouteDefinition {
            source: "snap".to_owned(),
            target: "layer.body.gain".to_owned(),
            depth: ModulationDepthDefinition {
                value: 24.0,
                unit: ModulationUnit::Decibels,
            },
            curve: ModulationCurve::Linear,
            depth_control: None,
        }],
    });
    // The release starts inside a control quantum, where the source is cut short.
    let events = [
        note_on(5, 1, 60, 100),
        ScheduledEvent {
            absolute_frame: 1_237,
            kind: sonalloy_runtime::process::ProcessEventKind::NoteOff { note_id: 1 },
        },
    ];

    let reference = render(&definition, 256, 2_400, &events);

    for block_size in [1, 7, 33] {
        let candidate = render(&definition, block_size, 2_400, &events);
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-5);
        }
    }
}

#[test]
fn analog_drift_is_deterministic_and_block_size_independent() {
    let mut definition = base_definition();
    definition.analog_drift = Some(AnalogDriftDefinition {
        pitch_cents: 25.0,
        filter_cents: 0.0,
        rate_hz: 2.0,
        seed: 0x414E_414C_4F47_4452,
    });
    let events = [note_on(3, 1, 60, 100)];
    let first = render(&definition, 64, 24_000, &events);
    let second = render(&definition, 64, 24_000, &events);
    assert_eq!(first.channels, second.channels);
    let reference = render(&definition, 16, 24_000, &events);
    for block_size in [1, 7, 17, 32, 64, 256] {
        let candidate = render(&definition, block_size, 24_000, &events);
        for (expected, actual) in reference.channels[0].iter().zip(&candidate.channels[0]) {
            assert_relative_eq!(*expected, *actual, epsilon = 1.0e-6);
        }
    }
    let early = fundamental_frequency(&reference.channels[0][2_000..10_000]);
    let late = fundamental_frequency(&reference.channels[0][16_000..24_000]);
    assert!((early - late).abs() > 0.1, "early {early} late {late}");
}

#[test]
fn polyphony_headroom_auto_scales_by_inverse_sqrt_polyphony() {
    let mut single = base_definition();
    single.performance = polyphonic(1);
    let mut sixteen = single.clone();
    sixteen.performance = polyphonic(16);
    let events = [note_on(0, 1, 60, 100)];
    let single_audio = render(&single, 64, 4_096, &events);
    let sixteen_audio = render(&sixteen, 64, 4_096, &events);
    for (reference, candidate) in single_audio.channels[0]
        .iter()
        .zip(&sixteen_audio.channels[0])
    {
        assert_relative_eq!(*reference * 0.25, *candidate, epsilon = 1.0e-6);
    }
}

#[test]
fn phase_mode_random_deterministic_varies_by_note_id_and_is_reproducible() {
    let mut definition = base_definition();
    definition.performance = polyphonic(1);
    let GeneratorDefinition::Oscillator(oscillator) = &mut definition.layers[0].generator else {
        panic!("reference generator must be an oscillator");
    };
    oscillator.waveform = OscillatorWaveform::Sine;
    oscillator.phase_mode = PhaseMode::RandomDeterministic;
    let first = render(&definition, 64, 256, &[note_on(0, 1, 60, 100)]);
    let repeated = render(&definition, 64, 256, &[note_on(0, 1, 60, 100)]);
    assert_eq!(first.channels, repeated.channels);
    let other_note = render(&definition, 64, 256, &[note_on(0, 2, 60, 100)]);
    let phase_difference = (phase_at(&first.channels[0][64..], 261.63)
        - phase_at(&other_note.channels[0][64..], 261.63))
    .rem_euclid(std::f64::consts::TAU);
    let phase_difference = phase_difference.min(std::f64::consts::TAU - phase_difference);
    assert!(
        phase_difference > 0.1,
        "note ids must start at distinct phases, difference {phase_difference} rad"
    );

    let GeneratorDefinition::Oscillator(oscillator) = &mut definition.layers[0].generator else {
        panic!("reference generator must be an oscillator");
    };
    oscillator.waveform = OscillatorWaveform::Saw;
    oscillator.hard_sync = Some(HardSyncDefinition { ratio: 2.0 });
    let first = render(&definition, 64, 256, &[note_on(0, 1, 60, 100)]);
    let repeated = render(&definition, 64, 256, &[note_on(0, 1, 60, 100)]);
    assert_eq!(first.channels, repeated.channels);
    let other_note = render(&definition, 64, 256, &[note_on(0, 2, 60, 100)]);
    let difference = first.channels[0]
        .iter()
        .zip(&other_note.channels[0])
        .map(|(left, right)| (left - right).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        difference > 0.05,
        "hard-synced phases differ by {difference}"
    );
}

fn phase_at(samples: &[f32], frequency_hz: f64) -> f64 {
    let mut real = 0.0_f64;
    let mut imaginary = 0.0_f64;
    for (index, sample) in samples.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
        real += f64::from(*sample) * phase.cos();
        imaginary -= f64::from(*sample) * phase.sin();
    }
    imaginary.atan2(real)
}
