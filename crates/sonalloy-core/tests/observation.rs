use std::path::PathBuf;
use std::sync::Arc;

use approx::assert_relative_eq;
use serde_json::{Value, json};
use sonalloy_core::{
    CompileContext, MusicalTimeChange, MusicalTimeMap, OfflineRender, OfflineRenderOutput,
    RenderObservation, RenderRequest, compile_instrument, render_offline,
};
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::process::{
    DEFAULT_TIME_SIGNATURE, ProcessEventKind, ProcessSpec, ScheduledEvent,
};
use sonalloy_runtime::trace::{
    RenderTraceReport, SignalSeries, TraceReport, TraceRequest, TraceSeries, TraceTargets,
};

const SAMPLE_RATE: f64 = 48_000.0;
const BLOCK_SIZE: usize = 257;

fn oscillator_layer(id: &str) -> Value {
    json!({
        "id": id,
        "enabled": true,
        "trigger": {
            "event": "note_on", "key_min": 0, "key_max": 127, "velocity_min": 1, "velocity_max": 127
        },
        "gain_db": -12.0,
        "pan": 0.3,
        "tuning_cents": 0.0,
        "envelope": {
            "attack_seconds": 0.002,
            "decay_seconds": 0.05,
            "sustain_level": 0.7,
            "release_seconds": 0.01
        },
        "generator": {
            "oscillator": { "waveform": { "type": "saw" }, "phase_mode": "reset", "phase": 0.0 }
        },
        "processors": []
    })
}

fn polyphonic(polyphony: u16) -> Value {
    json!({
        "mode": "polyphonic",
        "polyphony": polyphony,
        "voice_stealing": "quietest_releasing_then_oldest"
    })
}

fn compile(
    performance: &Value,
    layers: &[Value],
    voice_processors: &Value,
    modulation: &Value,
) -> Arc<CompiledInstrument> {
    let definition = serde_json::from_value(json!({
        "schema_version": 7,
        "metadata": { "name": "Observed", "author": null, "description": null },
        "performance": performance,
        "layers": layers,
        "voice_processors": voice_processors,
        "global_processors": [],
        "modulation": modulation,
        "macros": [],
        "vectors": []
    }))
    .expect("definition parses");
    let result = compile_instrument(
        &definition,
        &CompileContext {
            definition_base_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata/assets"),
            process_spec: ProcessSpec::new(SAMPLE_RATE, BLOCK_SIZE, 0, 2).expect("spec"),
        },
    );
    result
        .instrument
        .unwrap_or_else(|| panic!("definition compiles: {:?}", result.diagnostics))
}

fn event(absolute_frame: u64, kind: ProcessEventKind) -> ScheduledEvent {
    ScheduledEvent {
        absolute_frame,
        kind,
    }
}

fn note_on(frame: u64, note_id: u64, note_number: u8) -> ScheduledEvent {
    event(
        frame,
        ProcessEventKind::NoteOn {
            note_id,
            note_number,
            velocity: 100,
        },
    )
}

fn render(
    compiled: &Arc<CompiledInstrument>,
    duration_frames: u64,
    events: &[ScheduledEvent],
    observation: &RenderObservation,
) -> OfflineRenderOutput {
    render_offline(
        compiled,
        &OfflineRender {
            request: RenderRequest {
                sample_rate: SAMPLE_RATE,
                block_size: BLOCK_SIZE,
                duration_frames: duration_frames + compiled.reported_latency_frames() as u64,
                tail_frames: 0,
            },
            events,
            musical_time_map: &MusicalTimeMap::constant(120.0).expect("tempo map"),
            external_audio: None,
        },
        observation,
    )
    .expect("render succeeds")
}

fn trace(
    compiled: &Arc<CompiledInstrument>,
    duration_frames: u64,
    events: &[ScheduledEvent],
    targets: TraceTargets,
    start_frame: u64,
) -> TraceReport {
    render(
        compiled,
        duration_frames,
        events,
        &RenderObservation {
            trace: Some(TraceRequest {
                targets,
                every_frames: 100,
                start_frame,
            }),
            layer_stems: false,
        },
    )
    .trace
    .expect("trace was requested")
}

fn series(
    compiled: &Arc<CompiledInstrument>,
    duration_frames: u64,
    events: &[ScheduledEvent],
    ids: &[&str],
) -> TraceSeries {
    let signals = ids
        .iter()
        .map(|id| compiled.trace_signal(id).expect("signal resolves"))
        .collect();
    match trace(
        compiled,
        duration_frames,
        events,
        TraceTargets::Series(signals),
        0,
    ) {
        TraceReport::Series(series) => series,
        TraceReport::Breakdown(_) => panic!("a series was requested"),
    }
}

fn breakdown(
    compiled: &Arc<CompiledInstrument>,
    duration_frames: u64,
    events: &[ScheduledEvent],
    id: &str,
    start_frame: u64,
) -> RenderTraceReport {
    let handle = compiled.parameter_handle(id).expect("parameter exists");
    match trace(
        compiled,
        duration_frames,
        events,
        TraceTargets::Breakdown(vec![handle]),
        start_frame,
    ) {
        TraceReport::Breakdown(report) => report,
        TraceReport::Series(_) => panic!("a breakdown was requested"),
    }
}

/// Values of one signal for one entry of the voice table.
fn voice_values(signal: &SignalSeries, voice: u32) -> Vec<(u64, f32)> {
    signal
        .frames
        .iter()
        .zip(&signal.voices)
        .zip(&signal.values)
        .filter(|((_, index), _)| **index == voice)
        .map(|((frame, _), value)| (*frame, *value))
        .collect()
}

#[test]
fn a_series_records_the_values_of_the_route_breakdown() {
    let compiled = compile(
        &polyphonic(2),
        &[oscillator_layer("body")],
        &json!([]),
        &json!({
            "sources": [{
                "type": "lfo", "id": "wobble", "waveform": "triangle",
                "rate": { "value": 9.0, "unit": "per_second" }, "phase": 0.0, "phase_mode": "reset"
            }],
            "routes": [
                { "source": "wobble", "target": "layer.body.gain",
                  "depth": { "value": 3.0, "unit": "decibels" }, "curve": "linear" },
                { "source": "mod_wheel", "target": "layer.body.gain",
                  "depth": { "value": 6.0, "unit": "decibels" }, "curve": "linear" }
            ]
        }),
    );
    let events = [
        note_on(0, 1, 60),
        event(350, ProcessEventKind::ModWheel { value: 1.0 }),
        note_on(720, 2, 67),
        event(1_500, ProcessEventKind::NoteOff { note_id: 1 }),
    ];

    let report = breakdown(&compiled, 3_000, &events, "layer.body.gain", 0);
    let series = series(
        &compiled,
        3_000,
        &events,
        &["layer.body.gain", "source.wobble", "source.mod_wheel"],
    );

    let observations = &report.parameters[0].observations;
    let [gain, wobble, mod_wheel] = series.signals.as_slice() else {
        panic!("three signals were requested");
    };
    assert_eq!(gain.values.len(), observations.len());
    assert_eq!(wobble.values.len(), observations.len());
    for (index, observation) in observations.iter().enumerate() {
        let voice = observation.voice.expect("layer gain is per voice");
        assert_eq!(gain.frames[index], observation.frame);
        assert_eq!(
            series.voices[gain.voices[index] as usize].note_id,
            voice.note_id
        );
        assert_eq!(gain.values[index], observation.final_value);
        assert_eq!(wobble.values[index], observation.routes[0].raw);
        let shared = mod_wheel
            .frames
            .iter()
            .position(|frame| *frame == observation.frame)
            .expect("instrument signals are recorded at every frame");
        assert_eq!(mod_wheel.values[shared], observation.routes[1].raw);
    }
    assert_eq!(mod_wheel.voices, Vec::<u32>::new());
}

#[test]
fn trace_frames_are_relative_to_the_start_frame() {
    let compiled = compile(
        &polyphonic(1),
        &[oscillator_layer("body")],
        &json!([]),
        &json!(null),
    );
    let events = [note_on(0, 1, 60)];

    let whole = breakdown(&compiled, 1_000, &events, "layer.body.gain", 0);
    let late = breakdown(&compiled, 1_000, &events, "layer.body.gain", 400);

    let expected = whole.parameters[0]
        .observations
        .iter()
        .filter_map(|observation| observation.frame.checked_sub(400))
        .collect::<Vec<_>>();
    let frames = late.parameters[0]
        .observations
        .iter()
        .map(|observation| observation.frame)
        .collect::<Vec<_>>();
    assert_eq!(frames, expected);
    assert_eq!(frames.last(), Some(&600));
}

#[test]
fn a_stolen_note_keeps_its_identity_while_it_fades() {
    let compiled = compile(
        &polyphonic(1),
        &[oscillator_layer("body")],
        &json!([]),
        &json!(null),
    );

    let series = series(
        &compiled,
        2_000,
        &[note_on(0, 1, 60), note_on(1_000, 2, 67)],
        &["voice.pitch_hz"],
    );

    let [stolen, stealing] = series.voices.as_slice() else {
        panic!("two notes sounded: {:?}", series.voices);
    };
    assert_eq!((stolen.start_frame, stealing.start_frame), (0, 1_000));
    let stolen_end = stolen.end_frame.expect("the stolen note ends");
    assert!(stolen_end > 1_001 && stolen_end < 1_400, "{stolen_end}");
    assert_eq!(stealing.end_frame, None);
    let fading = voice_values(&series.signals[0], 0);
    assert!(fading.iter().any(|(frame, _)| *frame > 1_001));
    for (_, value) in fading {
        assert_relative_eq!(value, 261.625_57, epsilon = 1.0e-3);
    }
}

#[test]
fn legato_pitch_glides_continuously_to_the_next_note() {
    let compiled = compile(
        &json!({
            "mode": "monophonic", "legato": true,
            "portamento": { "time_seconds": 0.05 }
        }),
        &[oscillator_layer("body")],
        &json!([]),
        &json!(null),
    );

    let series = series(
        &compiled,
        6_000,
        &[note_on(0, 1, 57), note_on(1_000, 2, 69)],
        &["voice.pitch_hz", "layer.body.pitch_hz"],
    );

    assert_eq!(series.voices.len(), 2);
    assert_eq!(series.voices[0].voice_index, series.voices[1].voice_index);
    for signal in &series.signals {
        let values = &signal.values;
        assert_relative_eq!(values[0], 220.0, epsilon = 1.0e-3);
        assert_relative_eq!(values[values.len() - 1], 440.0, epsilon = 1.0e-3);
        assert!(
            values.windows(2).all(|pair| {
                let ratio = pair[1] / pair[0];
                (1.0..1.04).contains(&ratio)
            }),
            "{}: {values:?}",
            signal.descriptor.id
        );
    }
}

#[test]
fn layer_pitch_includes_tuning_and_pitch_bend() {
    let compiled = compile(
        &polyphonic(1),
        &[oscillator_layer("body")],
        &json!([]),
        &json!({
            "sources": [],
            "routes": [{
                "source": "pitch_bend", "target": "layer.body.tuning",
                "depth": { "value": 1200.0, "unit": "cents" }, "curve": "linear"
            }]
        }),
    );

    let series = series(
        &compiled,
        9_600,
        &[
            note_on(0, 1, 69),
            event(1, ProcessEventKind::PitchBend { value: 1.0 }),
        ],
        &["voice.pitch_hz", "layer.body.pitch_hz"],
    );

    let last = |signal: usize| *series.signals[signal].values.last().expect("value");
    assert_relative_eq!(last(0), 440.0, epsilon = 1.0e-3);
    assert_relative_eq!(last(1), 880.0, epsilon = 1.0e-2);
}

#[test]
fn layer_stems_add_up_to_the_unchanged_mix() {
    let mut late = oscillator_layer("late");
    late["generator"] = json!({
        "spectral": {
            "asset_a": {
                "path": "spectral-reference-a.wav",
                "sha256": "07a99e2d212ad1623e7959b812367b53571274131ce6f8a99c3d7ad5699fa6bd"
            },
            "root_note": 60, "fft_size": 2048, "position": 0.2, "freeze": 0.1,
            "blur_seconds": 0.08, "shift_hz": 110.0, "morph": 0.0, "phase_mode": "reset"
        }
    });
    let layers = [oscillator_layer("plain"), late];
    let transparent_limiter = json!([{
        "type": "limiter", "id": "guard", "ceiling_db": 0.0, "release_ms": 50.0,
        "input_gain_db": 0.0, "lookahead_ms": 5.0, "true_peak": false
    }]);
    let chord = [note_on(0, 1, 48), note_on(0, 2, 55)];
    let stealing = [chord[0], chord[1], note_on(1_500, 3, 60)];

    for (voice_processors, events) in [
        (&json!([]), stealing.as_slice()),
        (&transparent_limiter, chord.as_slice()),
    ] {
        let compiled = compile(&polyphonic(2), &layers, voice_processors, &json!(null));
        assert!(compiled.layer_alignment_latency_frames() > 0);

        let plain = render(&compiled, 4_000, events, &RenderObservation::default());
        let observed = render(
            &compiled,
            4_000,
            events,
            &RenderObservation {
                trace: None,
                layer_stems: true,
            },
        );

        assert_eq!(plain.audio, observed.audio);
        assert_eq!(plain.layer_stems, Vec::new());
        let ids = observed
            .layer_stems
            .iter()
            .map(|stem| stem.layer_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["plain", "late"]);
        for channel in 0..2 {
            let mix = &observed.audio.channels[channel][compiled.reported_latency_frames()..];
            assert_eq!(mix.len(), 4_000);
            for stem in &observed.layer_stems {
                assert_eq!(stem.audio.channels[channel].len(), mix.len());
            }
            for (frame, expected) in mix.iter().enumerate() {
                let sum = observed
                    .layer_stems
                    .iter()
                    .map(|stem| stem.audio.channels[channel][frame])
                    .sum::<f32>();
                assert_relative_eq!(sum, *expected, epsilon = 2.0e-6);
            }
        }
    }
}

#[test]
fn a_tempo_change_inside_a_control_quantum_applies_immediately() {
    let compiled = compile(
        &polyphonic(1),
        &[oscillator_layer("body")],
        &json!([]),
        &json!({
            "sources": [{
                "type": "lfo", "id": "synced", "waveform": "triangle",
                "rate": { "value": 1.0, "unit": "per_beat" }, "phase": 0.0, "phase_mode": "reset"
            }],
            "routes": [{
                "source": "synced", "target": "layer.body.tuning",
                "depth": { "value": 10.0, "unit": "cents" }, "curve": "linear"
            }]
        }),
    );
    let change_frame = 1_025;
    let tempo = |absolute_frame, tempo_bpm| MusicalTimeChange {
        absolute_frame,
        tempo_bpm,
        time_signature: DEFAULT_TIME_SIGNATURE,
    };
    let output = render_offline(
        &compiled,
        &OfflineRender {
            request: RenderRequest {
                sample_rate: SAMPLE_RATE,
                block_size: BLOCK_SIZE,
                duration_frames: 1_600,
                tail_frames: 0,
            },
            events: &[note_on(0, 1, 60)],
            musical_time_map: &MusicalTimeMap::new(vec![
                tempo(0, 60.0),
                tempo(change_frame, 960.0),
            ])
            .expect("tempo map"),
            external_audio: None,
        },
        &RenderObservation {
            trace: Some(TraceRequest {
                targets: TraceTargets::Series(vec![
                    compiled.trace_signal("source.synced").expect("signal"),
                ]),
                every_frames: 1_600,
                start_frame: 0,
            }),
            layer_stems: false,
        },
    )
    .expect("render succeeds");

    let Some(TraceReport::Series(series)) = output.trace else {
        panic!("a series was requested");
    };
    // A triangle rises from minus one to one over the first half of its cycle.
    let values = &series.signals[0].values;
    let frames_per_beat = 48_000.0;
    let beats = (1_025.0 + (1_600.0 - 1_025.0) * 16.0) / frames_per_beat;
    assert_relative_eq!(
        values[values.len() - 1],
        4.0 * beats - 1.0,
        epsilon = 1.0e-3
    );
}
