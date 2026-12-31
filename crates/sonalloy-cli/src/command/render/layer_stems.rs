use std::path::{Path, PathBuf};

use sonalloy_core::LayerStem;
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};

use crate::output::{CliFailure, LayerStemReport, OutputKind, PendingOutput, write_wav};
use crate::performance::is_windows_reserved_device_name;

/// Return the stem path of every enabled layer.
pub(super) fn layer_stem_paths(
    directory: &Path,
    compiled: &CompiledInstrument,
) -> Result<Vec<PathBuf>, CliFailure> {
    compiled
        .layers
        .iter()
        .map(|layer| {
            if is_windows_reserved_device_name(&layer.id) {
                return Err(CliFailure {
                    code: 2,
                    diagnostics: vec![
                        Diagnostic::error(
                            DiagnosticCode::WavOutputError,
                            "layer id is a Windows reserved device name and cannot name a stem",
                        )
                        .with_path("--layer-stems-dir")
                        .with_detail(&layer.id),
                    ],
                });
            }
            Ok(layer_stem_path(directory, &layer.id))
        })
        .collect()
}

/// Write every stem under a temporary name until the render succeeds.
pub(super) fn write_pending_layer_stems(
    directory: &Path,
    stems: &[LayerStem],
) -> Result<Vec<(LayerStemReport, PendingOutput)>, CliFailure> {
    std::fs::create_dir_all(directory)
        .map_err(|error| OutputKind::Wav.failure(directory, &error))?;
    stems
        .iter()
        .map(|stem| {
            let path = layer_stem_path(directory, &stem.layer_id);
            let pending = PendingOutput::create(&path, OutputKind::Wav)?;
            write_wav(pending.path(), &stem.audio).map_err(|error| CliFailure {
                code: 4,
                diagnostics: vec![error],
            })?;
            let report = LayerStemReport {
                layer_id: stem.layer_id.clone(),
                output: path.to_string_lossy().into_owned(),
            };
            Ok((report, pending))
        })
        .collect()
}

fn layer_stem_path(directory: &Path, layer_id: &str) -> PathBuf {
    directory.join(format!("{layer_id}.wav"))
}
