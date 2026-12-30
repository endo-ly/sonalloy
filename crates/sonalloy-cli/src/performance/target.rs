//! Comparison of a completed Score WAV with the Score's loudness target.

use serde::Serialize;
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};

use super::{FfmpegError, LoudnessMeasurement, LoudnessTarget};

/// Differences of the measured values from the target.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct LoudnessDeviation {
    pub(crate) integrated_lufs: f64,
    pub(crate) true_peak_db: f64,
    /// Absent without an LRA target, or when the LRA could not be measured.
    pub(crate) loudness_range_lu: Option<f64>,
}

/// The loudness target of a Score and how far the completed WAV is from it.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct MasterReport {
    pub(crate) target: LoudnessTarget,
    pub(crate) measured: LoudnessMeasurement,
    pub(crate) deviation: LoudnessDeviation,
}

/// Compares a measurement with the target. The report is absent when the
/// loudness could not be measured; the warnings then state the reason.
pub(crate) fn compare_with_target(
    target: LoudnessTarget,
    measurement: Result<LoudnessMeasurement, FfmpegError>,
) -> (Option<MasterReport>, Vec<Diagnostic>) {
    let warning = |path: &str, message: String| {
        Diagnostic::warning(DiagnosticCode::ValueOutOfRange, message).with_path(path)
    };
    let unchecked = |reason: &str| {
        let message = format!("loudness target could not be checked: {reason}");
        (None, vec![warning("meta.master", message)])
    };
    let measured = match measurement {
        Ok(measured) => measured,
        Err(error) if error.not_found => return unchecked("FFmpeg is not available on PATH"),
        Err(error) => return unchecked(&error.detail),
    };
    let (Some(integrated_lufs), Some(true_peak_db)) =
        (measured.integrated_lufs, measured.true_peak_db)
    else {
        return unchecked("the audio is silent or too short to measure");
    };
    let deviation = LoudnessDeviation {
        integrated_lufs: integrated_lufs - target.integrated_lufs,
        true_peak_db: true_peak_db - target.true_peak_db,
        loudness_range_lu: target
            .loudness_range_lu
            .zip(measured.loudness_range_lu)
            .map(|(target, measured)| measured - target),
    };
    let mut warnings = Vec::new();
    if deviation.true_peak_db > 0.0 {
        warnings.push(warning(
            "meta.master.max_true_peak_db",
            format!(
                "true peak exceeds the target ceiling by {:.2} dB",
                deviation.true_peak_db
            ),
        ));
    }
    if deviation.integrated_lufs.abs() > 0.5 {
        warnings.push(warning(
            "meta.master.target_lufs",
            format!(
                "integrated loudness differs from the target by {:+.2} LU",
                deviation.integrated_lufs
            ),
        ));
    }
    if let Some(range) = deviation.loudness_range_lu.filter(|range| *range > 0.5) {
        warnings.push(warning(
            "meta.master.target_lra_lu",
            format!("loudness range exceeds the target by {range:.2} LU"),
        ));
    }
    if target.loudness_range_lu.is_some() && measured.loudness_range_lu.is_none() {
        warnings.push(warning(
            "meta.master.target_lra_lu",
            "loudness range could not be checked: the audio is too short to measure".to_owned(),
        ));
    }
    let report = MasterReport {
        target,
        measured,
        deviation,
    };
    (Some(report), warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: LoudnessTarget = LoudnessTarget {
        integrated_lufs: -14.0,
        true_peak_db: -1.0,
        loudness_range_lu: Some(7.0),
    };

    fn warned_paths(measurement: Result<LoudnessMeasurement, FfmpegError>) -> (bool, Vec<String>) {
        let (report, warnings) = compare_with_target(TARGET, measurement);
        let paths = warnings
            .into_iter()
            .map(|warning| warning.path.expect("warning path"))
            .collect();
        (report.is_some(), paths)
    }

    #[test]
    fn warns_only_about_values_outside_the_target() {
        let measured = |integrated_lufs, true_peak_db, loudness_range_lu| {
            Ok(LoudnessMeasurement {
                integrated_lufs: Some(integrated_lufs),
                true_peak_db: Some(true_peak_db),
                loudness_range_lu,
            })
        };

        assert_eq!(
            warned_paths(measured(-13.5, -1.0, Some(3.0))),
            (true, vec![])
        );
        assert_eq!(
            warned_paths(measured(-20.0, 0.5, Some(9.0))),
            (
                true,
                vec![
                    "meta.master.max_true_peak_db".to_owned(),
                    "meta.master.target_lufs".to_owned(),
                    "meta.master.target_lra_lu".to_owned(),
                ]
            )
        );
        assert_eq!(
            warned_paths(measured(-14.0, -2.0, None)),
            (true, vec!["meta.master.target_lra_lu".to_owned()])
        );
    }

    #[test]
    fn unmeasured_loudness_warns_without_a_report() {
        let silent = LoudnessMeasurement {
            integrated_lufs: None,
            true_peak_db: None,
            loudness_range_lu: None,
        };
        let missing = FfmpegError {
            not_found: true,
            detail: "not found".to_owned(),
        };

        for measurement in [Ok(silent), Err(missing)] {
            assert_eq!(
                warned_paths(measurement),
                (false, vec!["meta.master".to_owned()])
            );
        }
    }
}
