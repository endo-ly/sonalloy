//! `FFmpeg` loudness measurements and MP3 encoding of completed audio files.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct LoudnessMeasurement {
    pub(crate) integrated_lufs: Option<f64>,
    pub(crate) true_peak_db: Option<f64>,
    pub(crate) loudness_range_lu: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ShortTermLoudness {
    /// End of the trailing three-second window, in seconds from render start.
    pub(crate) time_seconds: f64,
    pub(crate) short_term_lufs: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LoudnessAnalysis {
    #[serde(flatten)]
    pub(crate) measurement: LoudnessMeasurement,
    pub(crate) short_term_window_seconds: u32,
    pub(crate) short_term_interval_seconds: u32,
    pub(crate) short_term: Vec<ShortTermLoudness>,
}

#[derive(Debug)]
pub(crate) struct FfmpegError {
    pub(crate) not_found: bool,
    pub(crate) detail: String,
}

pub(crate) fn measure_loudness(input: &Path) -> Result<LoudnessMeasurement, FfmpegError> {
    analyze_loudness(input).map(|analysis| analysis.measurement)
}

pub(crate) fn analyze_loudness(input: &Path) -> Result<LoudnessAnalysis, FfmpegError> {
    let output = run_filter(
        input,
        "ebur128=metadata=1,ametadata=mode=print:key=lavfi.r128.S,loudnorm=I=-24:TP=-2:LRA=7:print_format=json",
    )?;
    let text = String::from_utf8_lossy(&output.stderr);
    let mut measurement = parse_measurement(&text)?;
    let short_term = parse_short_term(&text);
    if short_term.is_empty() {
        measurement.loudness_range_lu = None;
    }
    Ok(LoudnessAnalysis {
        measurement,
        short_term_window_seconds: 3,
        short_term_interval_seconds: 3,
        short_term,
    })
}

fn parse_short_term(text: &str) -> Vec<ShortTermLoudness> {
    let mut result = Vec::new();
    let mut timestamp = None;
    let mut next_end = 3.0;
    for line in text.lines() {
        if let Some((_, time)) = line.split_once("pts_time:") {
            timestamp = time
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<f64>().ok());
        }
        if let Some((_, value)) = line.split_once("lavfi.r128.S=")
            && let Some(time) = timestamp
        {
            // Metadata timestamps mark the START of a 100 ms scanner frame.
            if time + 0.100_001 >= next_end {
                // The scanner's formatted zero-energy sentinel is not a measured LUFS value.
                let lufs = (value.trim() != "-120.691")
                    .then(|| value.trim().parse::<f64>().ok())
                    .flatten()
                    .filter(|value| value.is_finite());
                result.push(ShortTermLoudness {
                    time_seconds: next_end,
                    short_term_lufs: lufs,
                });
                next_end += 3.0;
            }
        }
    }
    result
}

fn parse_measurement(text: &str) -> Result<LoudnessMeasurement, FfmpegError> {
    for (index, _) in text
        .char_indices()
        .filter(|(_, character)| *character == '{')
    {
        let mut deserializer = serde_json::Deserializer::from_str(&text[index..]);
        if let Ok(value) = Value::deserialize(&mut deserializer)
            && value.get("input_i").is_some()
        {
            let field = |name| -> Result<Option<f64>, FfmpegError> {
                let number = value
                    .get(name)
                    .and_then(|value| {
                        value
                            .as_f64()
                            .or_else(|| value.as_str().and_then(|value| value.parse::<f64>().ok()))
                    })
                    .ok_or_else(|| {
                        ffmpeg_error(format!("ffmpeg loudness report contains no numeric {name}"))
                    })?;
                Ok(number.is_finite().then_some(number))
            };
            let integrated_lufs = field("input_i")?;
            let lra = field("input_lra")?;
            return Ok(LoudnessMeasurement {
                integrated_lufs,
                true_peak_db: field("input_tp")?,
                // LRA is not defined when integrated loudness cannot be measured.
                loudness_range_lu: integrated_lufs.and(lra),
            });
        }
    }
    Err(ffmpeg_error("ffmpeg did not emit a loudness JSON report"))
}

fn run_filter(input: &Path, filter: &str) -> Result<Output, FfmpegError> {
    run_command(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-nostdin", "-i"])
            .arg(input)
            .args(["-af", filter, "-f", "null", "-"]),
    )
}

pub(crate) fn encode_mp3(input: &Path, output: &Path) -> Result<(), FfmpegError> {
    run_command(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-nostdin", "-y", "-i"])
            .arg(input)
            .args(["-vn", "-codec:a", "libmp3lame", "-b:a", "256k", "-f", "mp3"])
            .arg(output),
    )?;
    Ok(())
}

fn run_command(command: &mut Command) -> Result<Output, FfmpegError> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| FfmpegError {
            not_found: error.kind() == std::io::ErrorKind::NotFound,
            detail: error.to_string(),
        })?;
    if !output.status.success() {
        return Err(ffmpeg_error(String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(output)
}

fn ffmpeg_error(detail: impl Into<String>) -> FfmpegError {
    FfmpegError {
        not_found: false,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_audio_has_no_measured_loudness() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let directory = tempfile::tempdir().expect("directory");
        let silence = directory.path().join("silence.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&silence, spec).expect("silence");
        for _ in 0..48_000 {
            writer.write_sample(0.0_f32).expect("sample");
        }
        writer.finalize().expect("silence finalized");

        let analysis = analyze_loudness(&silence).expect("silence analysis");

        assert!(analysis.measurement.integrated_lufs.is_none());
        assert!(analysis.measurement.true_peak_db.is_none());
        assert!(analysis.short_term.is_empty());
    }
}
