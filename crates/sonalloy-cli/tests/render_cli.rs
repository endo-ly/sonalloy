mod support;

use assert_cmd::Command;
use midly::{Format, Header, MidiMessage, PitchBend, Smf, Timing, TrackEvent, TrackEventKind};
use support::fixture_path;
use tempfile::tempdir;

fn write_control_only_midi(directory: &std::path::Path) -> std::path::PathBuf {
    let path = directory.join("control-only.mid");
    let mut smf = Smf::new(Header::new(
        Format::SingleTrack,
        Timing::Metrical(480.into()),
    ));
    smf.tracks.push(vec![
        TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::PitchBend {
                    bend: PitchBend::from_int(0),
                },
            },
        },
        TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(midly::MetaMessage::EndOfTrack),
        },
    ]);
    smf.save(&path).expect("control-only MIDI fixture");
    path
}

fn write_sustain_midi(directory: &std::path::Path) -> std::path::PathBuf {
    let path = directory.join("sustain.mid");
    let mut smf = Smf::new(Header::new(
        Format::SingleTrack,
        Timing::Metrical(480.into()),
    ));
    smf.tracks.push(vec![
        TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::NoteOn {
                    key: 60.into(),
                    vel: 100.into(),
                },
            },
        },
        TrackEvent {
            delta: 240.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::Controller {
                    controller: 64.into(),
                    value: 127.into(),
                },
            },
        },
        TrackEvent {
            delta: 240.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::NoteOff {
                    key: 60.into(),
                    vel: 0.into(),
                },
            },
        },
        TrackEvent {
            delta: 240.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::Controller {
                    controller: 64.into(),
                    value: 0.into(),
                },
            },
        },
        TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(midly::MetaMessage::EndOfTrack),
        },
    ]);
    smf.save(&path).expect("sustain MIDI fixture");
    path
}

#[test]
fn render_note_uses_the_compiled_instrument() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("note.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "note",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("utf-8 definition path"),
            "--gate",
            "0.01",
            "--tail",
            "0.01",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("utf-8 output path"),
        ])
        .assert()
        .success();
    let reader = hound::WavReader::open(output).expect("rendered WAV");
    assert_eq!(reader.spec().channels, 2);
}

#[test]
fn render_note_reports_analysis_and_trace_without_changing_audio() {
    let directory = tempdir().expect("temporary directory");
    let plain_output = directory.path().join("plain.wav");
    let traced_output = directory.path().join("traced.wav");
    let definition = fixture_path("instruments/basic-poly-synth.json");
    let common_args = [
        "render",
        "note",
        definition.to_str().expect("definition path"),
        "--gate",
        "0.02",
        "--tail",
        "0.02",
        "--sample-rate",
        "48000",
        "--block-size",
        "257",
    ];

    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args(common_args)
        .args([
            "--output",
            plain_output.to_str().expect("plain output path"),
        ])
        .assert()
        .success();

    let traced = Command::cargo_bin("sonalloy")
        .expect("binary")
        .args(common_args)
        .args([
            "--analyze",
            "--trace",
            "layer.body.gain",
            "--trace",
            "voice.processor.tone.cutoff",
            "--trace-every-frames",
            "480",
            "--output",
            traced_output.to_str().expect("traced output path"),
            "--json",
        ])
        .output()
        .expect("traced render starts");
    assert!(traced.status.success());

    let report: serde_json::Value = serde_json::from_slice(&traced.stdout).expect("JSON report");
    assert_eq!(report["status"], "ok");
    assert_eq!(report["analysis"]["finite"], true);
    assert!(report["analysis"]["level"]["rms"].is_number());
    assert_eq!(
        report["trace"]["parameters"].as_array().map(Vec::len),
        Some(2)
    );
    for parameter in report["trace"]["parameters"]
        .as_array()
        .expect("trace parameters")
    {
        assert_ne!(
            parameter["observations"]
                .as_array()
                .expect("trace observations")
                .as_slice(),
            [] as [serde_json::Value; 0]
        );
    }

    let plain_samples = hound::WavReader::open(plain_output)
        .expect("plain WAV")
        .into_samples::<f32>()
        .map(|sample| sample.expect("plain sample"))
        .collect::<Vec<_>>();
    let traced_samples = hound::WavReader::open(traced_output)
        .expect("traced WAV")
        .into_samples::<f32>()
        .map(|sample| sample.expect("traced sample"))
        .collect::<Vec<_>>();
    assert_eq!(plain_samples.len(), traced_samples.len());
    assert!(
        plain_samples
            .iter()
            .zip(traced_samples)
            .all(|(plain, traced)| (plain - traced).abs() <= 1.0e-5)
    );
}

#[test]
fn render_events_writes_a_trace_file_and_layer_stems() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("events.json");
    std::fs::write(
        &events,
        r#"{"events":[
            {"absolute_frame":0,"type":"note_on","note_id":4,"note":48,"velocity":100},
            {"absolute_frame":2400,"type":"note_off","note_id":4}
        ]}"#,
    )
    .expect("events");
    let output = directory.path().join("mix.wav");
    let trace_output = directory.path().join("mix.trace.json");
    let stems = directory.path().join("stems");

    let rendered = Command::cargo_bin("sonalloy")
        .expect("binary")
        .args(["render", "events"])
        .arg(fixture_path("instruments/basic-generators-reference.json"))
        .arg(&events)
        .args(["--duration-frames", "4800", "--tail", "0", "--json"])
        .args(["--trace", "voice.pitch_hz", "--trace", "layer.square.gain"])
        .args(["--trace-every-frames", "1000"])
        .arg("--trace-output")
        .arg(&trace_output)
        .arg("--layer-stems-dir")
        .arg(&stems)
        .arg("--output")
        .arg(&output)
        .assert()
        .success()
        .get_output()
        .clone();

    let report: serde_json::Value = serde_json::from_slice(&rendered.stdout).expect("JSON report");
    assert!(report.get("trace").is_none());
    assert_eq!(report["trace_output"], trace_output.to_str().expect("path"));
    let trace: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&trace_output).expect("trace file"))
            .expect("trace JSON");
    assert_eq!(trace["schema_version"], 1);
    assert_eq!(trace["sample_rate"], 48_000);
    assert_eq!(trace["every_frames"], 1_000);
    assert_eq!(trace["voices"].as_array().map(Vec::len), Some(1));
    assert_eq!(trace["voices"][0]["part"], serde_json::Value::Null);
    assert_eq!(trace["voices"][0]["note_id"], 4);
    let pitch = &trace["signals"][0];
    assert_eq!(pitch["id"], "voice.pitch_hz");
    assert_eq!(pitch["unit"], "hertz");
    assert_eq!(pitch["scope"], "voice");
    let frequency = pitch["values"][0].as_f64().expect("pitch");
    assert!((frequency - 130.812_783).abs() < 1.0e-3, "{frequency}");
    assert_eq!(trace["signals"][1]["id"], "layer.square.gain");

    let mix_frames = hound::WavReader::open(&output).expect("mix").duration();
    let layers = report["layer_stems"].as_array().expect("layer stems");
    assert_eq!(layers.len(), 6);
    for layer in layers {
        let path = layer["output"].as_str().expect("stem path");
        let stem = hound::WavReader::open(path).expect("stem");
        assert_eq!(stem.duration(), mix_frames, "{path}");
    }
}

#[test]
fn unobservable_trace_targets_and_colliding_outputs_are_rejected() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("note.wav");
    let trace_output = directory.path().join("note.trace.json");
    let output_path = output.to_str().expect("output path");
    let trace_path = trace_output.to_str().expect("trace path");
    let definition = fixture_path("instruments/basic-generators-reference.json");
    let definition_path = definition.to_str().expect("definition path");
    let original_definition = std::fs::read(&definition).expect("definition");
    let cases: [(&[&str], &str); 6] = [
        (
            &[
                "--trace",
                "layer.white.pitch_hz",
                "--trace-output",
                trace_path,
            ],
            "TRACE_TARGET_INVALID",
        ),
        (
            &["--trace", "source.velocity", "--trace-output", trace_path],
            "TRACE_TARGET_INVALID",
        ),
        (&["--trace", "voice.pitch_hz"], "TRACE_TARGET_INVALID"),
        (
            &[
                "--trace",
                "layer.missing.gain",
                "--trace-output",
                trace_path,
            ],
            "PARAMETER_NOT_FOUND",
        ),
        (
            &[
                "--trace",
                "layer.square.gain",
                "--trace-output",
                output_path,
            ],
            "WAV_OUTPUT_ERROR",
        ),
        (
            &[
                "--trace",
                "layer.square.gain",
                "--trace-output",
                definition_path,
            ],
            "WAV_OUTPUT_ERROR",
        ),
    ];

    for (arguments, code) in cases {
        let failed = Command::cargo_bin("sonalloy")
            .expect("binary")
            .args([
                "render",
                "note",
                definition_path,
                "--json",
                "--output",
                output_path,
            ])
            .args(arguments)
            .assert()
            .code(2)
            .get_output()
            .clone();

        let report: serde_json::Value =
            serde_json::from_slice(&failed.stdout).expect("JSON report");
        assert_eq!(report["diagnostics"][0]["code"], code, "{arguments:?}");
        assert!(!output.exists() && !trace_output.exists(), "{arguments:?}");
    }
    assert_eq!(
        std::fs::read(&definition).expect("definition remains"),
        original_definition
    );
}

#[test]
fn render_events_supports_parameter_and_external_control_events() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("events.json");
    std::fs::write(
        &events,
        r#"{
          "events": [
            {"absolute_frame": 0, "type": "note_on", "note_id": 1, "note": 60, "velocity": 100},
            {"absolute_frame": 128, "type": "parameter_change", "parameter": "layer.body.gain", "native_value": 6.8},
            {"absolute_frame": 256, "type": "pitch_bend", "value": 0.5},
            {"absolute_frame": 384, "type": "mod_wheel", "value": 1.0},
            {"absolute_frame": 512, "type": "aftertouch", "value": 0.75},
            {"absolute_frame": 768, "type": "note_off", "note_id": 1}
          ]
        }"#,
    )
    .expect("event sequence fixture");
    let output = directory.path().join("events.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            events.to_str().expect("events path"),
            "--duration-frames",
            "1024",
            "--tail",
            "0",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"status\":\"ok\""));
    let mut reader = hound::WavReader::open(output).expect("event render output");
    assert_eq!(reader.duration(), 1024);
    assert!(
        reader
            .samples::<f32>()
            .map(|sample| sample.expect("valid sample"))
            .all(f32::is_finite)
    );
}

#[test]
fn score_and_frame_ramps_render_the_same_filter_sweep() {
    let directory = tempdir().expect("directory");
    let pattern = directory.path().join("ramp.score.yaml");
    let events = directory.path().join("ramp-events.json");
    let definition = fixture_path("instruments/basic-poly-synth.json");
    let score = serde_json::json!({"meta":{"title":"Sweep","bpm":120,"meter":"4/4","tuning":"12edo","gate":1},"form":[{"section":"phrase","bars":2,"last_bar_quarters":2,"tonic":"C","scale":"ionian"}],"sections":{"phrase":{"parts":{"main":{"instrument":"part","phrase":["1:20 .:4"]}},"events":[{"kind":"automation","instrument":"part","at":{"bar":1,"step":3},"duration_quarters":4,"parameter":"voice.processor.tone.cutoff","from_value":1200,"to_value":8000}]}},"instruments":{"part":{"definition":definition}}});
    std::fs::write(
        &pattern,
        serde_json::to_string_pretty(&score).expect("score YAML"),
    )
    .expect("score");
    std::fs::write(&events, r#"{"events":[
        {"absolute_frame":0,"type":"note_on","note_id":0,"note":60,"velocity":100},
        {"absolute_frame":12000,"type":"parameter_ramp","duration_frames":96000,"parameter":"voice.processor.tone.cutoff","from_value":1200,"to_value":8000},
        {"absolute_frame":120000,"type":"note_off","note_id":0}
    ]}"#).expect("events");
    let definition = fixture_path("instruments/basic-poly-synth.json");
    let mut renders = Vec::new();
    for (kind, input, block_size) in [
        ("score", &pattern, "257"),
        ("events", &events, "257"),
        ("events", &events, "64"),
    ] {
        let output = directory.path().join(format!("{kind}-{block_size}.wav"));
        let mut command = Command::cargo_bin("sonalloy").expect("binary");
        command.args(["render", kind]);
        if kind == "events" {
            command.arg(&definition);
        }
        command
            .arg(input)
            .args([
                "--sample-rate",
                "48000",
                "--block-size",
                block_size,
                "--tail",
                "0",
                "--output",
            ])
            .arg(&output);
        if kind == "events" {
            command.args(["--duration-frames", "144000"]);
        }
        if kind == "score" {
            command.args([
                "--trace",
                "part:voice.processor.tone.cutoff",
                "--trace-every-frames",
                "12000",
                "--json",
            ]);
        }
        let rendered = command.assert().success().get_output().clone();
        if kind == "score" {
            let report: serde_json::Value =
                serde_json::from_slice(&rendered.stdout).expect("trace report");
            assert_ne!(
                report["parts"][0]["traces"][0]["parameters"][0]["observations"]
                    .as_array()
                    .expect("observations"),
                &[] as &[serde_json::Value]
            );
        }
        renders.push(
            hound::WavReader::open(output)
                .expect("WAV")
                .samples::<f32>()
                .map(Result::unwrap)
                .collect::<Vec<_>>(),
        );
    }

    assert!(renders[0].iter().any(|sample| sample.abs() > 0.01));
    for render in &renders[1..] {
        assert_eq!(render.len(), renders[0].len());
        assert!(
            render
                .iter()
                .zip(&renders[0])
                .all(|(left, right)| (left - right).abs() <= 1.0e-5)
        );
    }
}

#[test]
fn frame_ramps_reject_invalid_duration_and_parameter_endpoints() {
    let directory = tempdir().expect("directory");
    let input = directory.path().join("invalid-ramp.json");
    let output = directory.path().join("invalid.wav");
    for (duration, parameter, from_value, to_value) in [
        (0_u64, "layer.body.gain", 0.0, 0.0),
        (1025, "layer.body.gain", 0.0, 0.0),
        (u64::MAX, "layer.body.gain", 0.0, 0.0),
        (128, "layer.missing.gain", 0.0, 0.0),
        (128, "layer.body.gain", 0.0, 1000.0),
        (128, "layer.body.gain", 1000.0, 0.0),
    ] {
        std::fs::write(
            &input,
            serde_json::to_vec(&serde_json::json!({"events":[{
                "absolute_frame":0,"type":"parameter_ramp","duration_frames":duration,
                "parameter":parameter,"from_value":from_value,"to_value":to_value
            }]}))
            .expect("JSON"),
        )
        .expect("input");
        Command::cargo_bin("sonalloy")
            .expect("binary")
            .args(["render", "events"])
            .arg(fixture_path("instruments/basic-poly-synth.json"))
            .arg(&input)
            .args(["--duration-frames", "1024", "--output"])
            .arg(&output)
            .assert()
            .failure();
        assert!(!output.exists());
    }
}

#[test]
fn single_instrument_renders_report_required_and_unused_audio_input() {
    let directory = tempdir().expect("directory");
    let output = directory.path().join("missing-input.wav");
    for kind in ["note", "events", "midi"] {
        let mut command = Command::cargo_bin("sonalloy").expect("binary");
        command
            .args(["render", kind])
            .arg(fixture_path("instruments/sidechain-ducking.json"));
        match kind {
            "events" => {
                command
                    .arg("missing-events.json")
                    .args(["--duration-frames", "1024"]);
            }
            "midi" => {
                command.arg("missing-midi.mid");
            }
            _ => {}
        }
        command
            .args(["--output"])
            .arg(&output)
            .arg("--json")
            .assert()
            .code(2)
            .stdout(predicates::str::contains("\"AUDIO_INPUT_REQUIRED\""))
            .stdout(predicates::str::contains(
                "external audio input is required; specify --audio-input <WAV>",
            ));
        assert!(!output.exists());
    }
    for input in ["missing-input.wav", "silence"] {
        Command::cargo_bin("sonalloy")
            .expect("binary")
            .args(["render", "note"])
            .arg(fixture_path("instruments/basic-poly-synth.json"))
            .args(["--audio-input", input, "--output"])
            .arg(&output)
            .arg("--json")
            .assert()
            .code(2)
            .stdout(predicates::str::contains(
                "external audio input is not used by this instrument",
            ));
    }
}

#[test]
fn render_events_accepts_external_audio_input() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("external-audio.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/sidechain-ducking.json")
                .to_str()
                .expect("utf-8 definition path"),
            fixture_path("events/sidechain-ducking.json")
                .to_str()
                .expect("utf-8 event path"),
            "--audio-input",
            fixture_path("assets/sidechain-kick.wav")
                .to_str()
                .expect("utf-8 audio path"),
            "--duration-frames",
            "72001",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--tail",
            "0",
            "--output",
            output.to_str().expect("utf-8 output path"),
            "--analyze",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"status\":\"ok\""));

    let mut reader = hound::WavReader::open(output).expect("external audio WAV");
    assert_eq!(reader.spec().channels, 2);
    let samples = reader
        .samples::<f32>()
        .map(|sample| sample.expect("finite external audio sample"))
        .collect::<Vec<_>>();
    assert!(samples.iter().all(|sample| sample.is_finite()));
    assert!(samples.iter().any(|sample| sample.abs() > 0.01));
}

#[test]
fn silence_audio_input_matches_a_silent_stereo_wav() {
    let directory = tempdir().expect("temporary directory");
    let definition = fixture_path("instruments/sidechain-ducking.json");
    let events = fixture_path("events/sidechain-ducking.json");
    let silent_wav = directory.path().join("silence.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&silent_wav, spec).expect("silent WAV");
    for _ in 0..72_001 * 2 {
        writer.write_sample(0.0_f32).expect("silence sample");
    }
    writer.finalize().expect("silent WAV finalized");

    let render = |audio_input: &str, label: &str| {
        let output = directory.path().join(format!("{label}.wav"));
        Command::cargo_bin("sonalloy")
            .expect("binary")
            .args(["render", "events"])
            .arg(&definition)
            .arg(&events)
            .arg("--audio-input")
            .arg(audio_input)
            .args([
                "--duration-frames",
                "72001",
                "--sample-rate",
                "48000",
                "--block-size",
                "257",
                "--tail",
                "0",
                "--output",
            ])
            .arg(&output)
            .arg("--json")
            .assert()
            .success();
        hound::WavReader::open(output)
            .expect("rendered WAV")
            .into_samples::<f32>()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    };
    let silence = render("silence", "silence-input");
    let file = render(silent_wav.to_str().expect("UTF-8 path"), "silent-wav-input");
    assert_eq!(silence, file);
}

#[test]
fn render_events_accepts_sustain_pedal_events() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("sustain-events.json");
    std::fs::write(
        &events,
        r#"{
          "events": [
            {"absolute_frame": 0, "type": "note_on", "note_id": 1, "note": 60, "velocity": 100},
            {"absolute_frame": 128, "type": "sustain_pedal", "down": true},
            {"absolute_frame": 256, "type": "note_off", "note_id": 1},
            {"absolute_frame": 384, "type": "sustain_pedal", "down": false}
          ]
        }"#,
    )
    .expect("sustain event sequence fixture");
    let output = directory.path().join("sustain-events.wav");

    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            events.to_str().expect("events path"),
            "--duration-frames",
            "512",
            "--tail",
            "0",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"status\":\"ok\""));
}

#[test]
fn render_events_reset_check_reports_a_bit_exact_comparison() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("events.json");
    std::fs::write(
        &events,
        r#"{
          "events": [
            {"absolute_frame": 0, "type": "note_on", "note_id": 1, "note": 60, "velocity": 100},
            {"absolute_frame": 512, "type": "note_off", "note_id": 1}
          ]
        }"#,
    )
    .expect("event sequence fixture");
    let output = directory.path().join("reset-check.wav");
    let report = Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            events.to_str().expect("events path"),
            "--duration-frames",
            "1024",
            "--tail",
            "0",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--reset-check",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .output()
        .expect("reset-check render starts");
    assert!(report.status.success());
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).expect("JSON report");
    assert_eq!(report["status"], "ok");
    assert_eq!(report["reset_comparison"]["compatible"], true);
    assert_eq!(report["reset_comparison"]["max_abs_difference"], 0.0);
    assert_eq!(report["reset_comparison"]["rms_difference"], 0.0);
    assert_eq!(report["reset_comparison"]["different_sample_count"], 0);
    assert!(output.exists());
}

#[test]
fn render_events_rejects_an_unknown_parameter_before_rendering() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("events.json");
    std::fs::write(
        &events,
        r#"{"events":[{"absolute_frame":0,"type":"parameter_change","parameter":"layer.missing.gain","native_value":-24.0}]}"#,
    )
    .expect("event sequence fixture");
    let output = directory.path().join("events.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            events.to_str().expect("events path"),
            "--duration-frames",
            "128",
            "--tail",
            "0",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .assert()
        .code(2)
        .stdout(predicates::str::contains("\"PARAMETER_NOT_FOUND\""));
    assert!(!output.exists());
}

#[test]
fn render_events_rejects_descending_absolute_frames_before_rendering() {
    let directory = tempdir().expect("temporary directory");
    let events = directory.path().join("events.json");
    std::fs::write(
        &events,
        r#"{
          "events": [
            {"absolute_frame": 128, "type": "note_on", "note_id": 1, "note": 60, "velocity": 100},
            {"absolute_frame": 64, "type": "note_off", "note_id": 1}
          ]
        }"#,
    )
    .expect("event sequence fixture");
    let output = directory.path().join("events.wav");

    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "events",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            events.to_str().expect("events path"),
            "--duration-frames",
            "256",
            "--tail",
            "0",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .assert()
        .code(2)
        .stdout(predicates::str::contains("\"EVENT_ORDER_INVALID\""));
    assert!(!output.exists());
}

#[test]
fn render_midi_converts_tempo_and_note_events() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("midi.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "midi",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("utf-8 definition path"),
            fixture_path("midi/basic-poly-synth-phrase.mid")
                .to_str()
                .expect("utf-8 MIDI path"),
            "--tail",
            "0.01",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("utf-8 output path"),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"status\":\"ok\""));
    let reader = hound::WavReader::open(output).expect("rendered MIDI WAV");
    assert!(reader.duration() > 0);
}

#[test]
fn render_midi_converts_external_controls() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("external-controls.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "midi",
            fixture_path("instruments/expressive-hybrid-lead.json")
                .to_str()
                .expect("definition path"),
            fixture_path("midi/expressive-hybrid-controls.mid")
                .to_str()
                .expect("MIDI path"),
            "--tail",
            "0.5",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"status\":\"ok\""));
    let mut reader = hound::WavReader::open(output).expect("external control WAV");
    let samples: Vec<f32> = reader
        .samples()
        .map(|sample| sample.expect("finite sample"))
        .collect();
    assert!(samples.iter().all(|sample| sample.is_finite()));
    assert!(samples.iter().any(|sample| sample.abs() > 0.01));
}

#[test]
fn render_midi_converts_sustain_cc64() {
    let directory = tempdir().expect("temporary directory");
    let midi = write_sustain_midi(directory.path());
    let output = directory.path().join("sustain.wav");

    let report = Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "midi",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("definition path"),
            midi.to_str().expect("MIDI path"),
            "--tail",
            "0",
            "--sample-rate",
            "48000",
            "--block-size",
            "257",
            "--output",
            output.to_str().expect("output path"),
            "--json",
        ])
        .output()
        .expect("sustain MIDI render starts");
    assert!(report.status.success());
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).expect("JSON report");
    assert_eq!(report["status"], "ok");
    assert!(report.get("diagnostics").is_none());
    assert!(output.exists());
}

#[test]
fn render_midi_rejects_control_only_input() {
    let directory = tempdir().expect("temporary directory");
    let midi = write_control_only_midi(directory.path());
    let output = directory.path().join("control-only.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "midi",
            fixture_path("instruments/basic-poly-synth.json")
                .to_str()
                .expect("utf-8 definition path"),
            midi.to_str().expect("utf-8 MIDI path"),
            "--sample-rate",
            "48000",
            "--block-size",
            "64",
            "--output",
            output.to_str().expect("utf-8 output path"),
            "--json",
        ])
        .assert()
        .code(2)
        .stdout(predicates::str::contains(
            "MIDI file contains no note events",
        ));
    assert!(!output.exists());
}

#[test]
fn render_score_rejects_asset_and_stem_overwrites_without_changing_the_asset() {
    let directory = tempdir().expect("temporary directory");
    let asset = fixture_path("assets/metal-hit.wav");
    let original_asset = std::fs::read(&asset).expect("source WAV");
    let aliased_asset_output = asset
        .parent()
        .expect("asset directory")
        .join("missing-output-dir")
        .join("..")
        .join("metal-hit.wav");
    let definition = fixture_path("instruments/mapped-sample-instrument.json");
    let write_score = |path: &std::path::Path, instrument_id: &str| {
        let score = serde_json::json!({
            "meta": {"title":"Asset guard", "bpm":120, "meter":"4/4", "tuning":"12edo", "gate":1},
            "form": [{"section":"phrase", "bars":1, "tonic":"C", "scale":"ionian"}],
            "sections": {"phrase":{"parts":{"main":{"instrument":instrument_id, "phrase":["1:4 .:12"]}}}},
            "instruments": {instrument_id:{"definition":definition}}
        });
        std::fs::write(path, serde_json::to_vec(&score).expect("Score JSON")).expect("write Score");
    };

    let mix_score = directory.path().join("asset-mix.score.yaml");
    write_score(&mix_score, "sampled");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "score",
            mix_score.to_str().expect("Score path"),
            "--tail",
            "0",
            "--output",
            aliased_asset_output.to_str().expect("asset output alias"),
        ])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("referenced asset"));
    assert_eq!(
        std::fs::read(&asset).expect("source WAV remains"),
        original_asset
    );

    let stem_score = directory.path().join("asset-stem.score.yaml");
    write_score(&stem_score, "metal-hit");
    let mix_output = directory.path().join("mix.wav");
    Command::cargo_bin("sonalloy")
        .expect("binary")
        .args([
            "render",
            "score",
            stem_score.to_str().expect("Score path"),
            "--tail",
            "0",
            "--output",
            mix_output.to_str().expect("mix path"),
            "--stems-dir",
            asset
                .parent()
                .expect("asset directory")
                .to_str()
                .expect("stem directory"),
        ])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("referenced asset"));
    assert_eq!(
        std::fs::read(&asset).expect("source WAV remains"),
        original_asset
    );
    assert!(!mix_output.exists());
}

#[test]
fn invalid_cli_arguments_fail_before_any_output_is_written() {
    let directory = tempdir().expect("temporary directory");
    let output = directory.path().join("note.wav");
    let output_path = output.to_str().expect("utf-8 output path").to_owned();
    let definition = fixture_path("instruments/basic-poly-synth.json")
        .to_str()
        .expect("utf-8 definition path")
        .to_owned();
    let cases: [(&[&str], &str); 3] = [
        (
            &[
                "render",
                "note",
                &definition,
                "--velocity",
                "128",
                "--output",
                &output_path,
            ],
            "invalid value",
        ),
        (
            &[
                "render",
                "note",
                &definition,
                "--note",
                "128",
                "--output",
                &output_path,
            ],
            "invalid value",
        ),
        (
            &[
                "dev",
                "render-sine",
                "--block-size",
                "0",
                "--output",
                &output_path,
            ],
            "expected a positive integer",
        ),
    ];
    for (arguments, message) in cases {
        Command::cargo_bin("sonalloy")
            .expect("binary")
            .args(arguments)
            .assert()
            .code(2)
            .stdout(predicates::str::is_empty())
            .stderr(predicates::str::contains(message));
        assert!(!output.exists(), "{arguments:?} must not write audio");
    }
}
