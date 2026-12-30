use std::io::Write as _;
use std::path::PathBuf;

use clap::Args;
use serde::Serialize;
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::trace::{
    SeriesVoice, TraceRequest, TraceScope, TraceSeries, TraceSignal, TraceSignalDescriptor,
    TraceSignalError, TraceTargets,
};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};

use crate::output::{CliFailure, OutputKind, PendingOutput};

const DEFAULT_TRACE_EVERY_FRAMES: usize = 480;
const TRACE_FILE_SCHEMA_VERSION: u32 = 1;

/// Trace options shared by the render commands.
#[derive(Debug, Args, Default)]
pub(super) struct TraceArgs {
    /// Trace a Dynamic Parameter ID; may be repeated. With `--trace-output`, observation-only IDs
    /// from `trace_signals` of `instrument inspect` are also accepted. `render score` takes
    /// [`instrument_id`:]`id` and traces every matching instrument.
    #[arg(id = "trace", long = "trace", value_name = "ID")]
    pub(super) ids: Vec<String>,
    /// Trace interval in frames (positive; default: 480).
    #[arg(long = "trace-every-frames", value_name = "FRAMES", requires = "trace", value_parser = crate::command::parse_positive_usize)]
    pub(super) trace_every_frames: Option<usize>,
    /// Write the traced values to this JSON file in a compact columnar form instead of reporting
    /// their route breakdown on standard output.
    #[arg(long, value_name = "PATH", requires = "trace")]
    pub(super) trace_output: Option<PathBuf>,
}

impl TraceArgs {
    /// Resolve the requested IDs against the only instrument of a render.
    pub(super) fn resolve(
        &self,
        compiled: &CompiledInstrument,
    ) -> Result<Option<TraceRequest>, CliFailure> {
        let mut selection = Vec::new();
        for id in &self.ids {
            let signal = self
                .resolve_signal(compiled, id)
                .map_err(|error| target_failure(error, id))?;
            select(&mut selection, signal);
        }
        Ok(self.request(selection, 0))
    }

    /// Resolve the requested IDs against each Score instrument.
    ///
    /// Observation starts at `start_frame`, so that preroll does not appear in the trace.
    pub(super) fn resolve_parts(
        &self,
        parts: &[(&str, &CompiledInstrument)],
        start_frame: u64,
    ) -> Result<Vec<Option<TraceRequest>>, CliFailure> {
        let mut selections = vec![Vec::new(); parts.len()];
        for requested in &self.ids {
            let (part_id, id) = requested
                .split_once(':')
                .map_or((None, requested.as_str()), |(part, id)| (Some(part), id));
            let mut matched = false;
            let mut failure = TargetError::Signal(TraceSignalError::NotFound);
            for ((part, compiled), selection) in parts.iter().zip(&mut selections) {
                if part_id.is_some_and(|part_id| part_id != *part) {
                    continue;
                }
                match self.resolve_signal(compiled, id) {
                    Ok(signal) => {
                        select(selection, signal);
                        matched = true;
                    }
                    Err(TargetError::Signal(TraceSignalError::NotFound)) => {}
                    Err(error) => failure = error,
                }
            }
            if !matched {
                return Err(target_failure(failure, requested));
            }
        }
        Ok(selections
            .into_iter()
            .map(|selection| self.request(selection, start_frame))
            .collect())
    }

    /// Create the empty trace file when `--trace-output` is given.
    pub(super) fn file(&self, sample_rate: u32) -> Option<TraceFile> {
        let path = self.trace_output.clone()?;
        Some(TraceFile {
            path,
            schema_version: TRACE_FILE_SCHEMA_VERSION,
            sample_rate,
            every_frames: self.every_frames(),
            voices: Vec::new(),
            signals: Vec::new(),
        })
    }

    fn every_frames(&self) -> usize {
        self.trace_every_frames
            .unwrap_or(DEFAULT_TRACE_EVERY_FRAMES)
    }

    fn resolve_signal(
        &self,
        compiled: &CompiledInstrument,
        id: &str,
    ) -> Result<TraceSignal, TargetError> {
        let signal = compiled.trace_signal(id).map_err(TargetError::Signal)?;
        if self.trace_output.is_none() && signal.parameter().is_none() {
            return Err(TargetError::RequiresOutput);
        }
        Ok(signal)
    }

    fn request(&self, signals: Vec<TraceSignal>, start_frame: u64) -> Option<TraceRequest> {
        if signals.is_empty() {
            return None;
        }
        let targets = if self.trace_output.is_some() {
            TraceTargets::Series(signals)
        } else {
            TraceTargets::Breakdown(signals.iter().filter_map(TraceSignal::parameter).collect())
        };
        Some(TraceRequest {
            targets,
            every_frames: self.every_frames(),
            start_frame,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum TargetError {
    Signal(TraceSignalError),
    RequiresOutput,
}

fn select(selection: &mut Vec<TraceSignal>, signal: TraceSignal) {
    if !selection.contains(&signal) {
        selection.push(signal);
    }
}

fn target_failure(error: TargetError, id: &str) -> CliFailure {
    let (code, message) = match error {
        TargetError::Signal(error @ TraceSignalError::NotFound) => {
            (DiagnosticCode::ParameterNotFound, error.to_string())
        }
        TargetError::Signal(
            error @ (TraceSignalError::UnpitchedLayer | TraceSignalError::UnusedSource),
        ) => (DiagnosticCode::TraceTargetInvalid, error.to_string()),
        TargetError::RequiresOutput => (
            DiagnosticCode::TraceTargetInvalid,
            "observation-only trace ids require --trace-output".to_owned(),
        ),
    };
    CliFailure {
        code: 2,
        diagnostics: vec![
            Diagnostic::error(code, message)
                .with_path("--trace")
                .with_detail(id),
        ],
    }
}

/// Contents of the file written by `--trace-output`.
#[derive(Debug, Serialize)]
pub(super) struct TraceFile {
    #[serde(skip)]
    path: PathBuf,
    schema_version: u32,
    sample_rate: u32,
    every_frames: usize,
    voices: Vec<FileVoice>,
    signals: Vec<FileSignal>,
}

#[derive(Debug, Serialize)]
struct FileVoice {
    part: Option<String>,
    #[serde(flatten)]
    voice: SeriesVoice,
}

#[derive(Debug, Serialize)]
struct FileSignal {
    part: Option<String>,
    #[serde(flatten)]
    descriptor: TraceSignalDescriptor,
    frames: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voices: Option<Vec<u32>>,
    values: Vec<f32>,
}

impl TraceFile {
    /// Append the series of one instrument, renumbering its voices into the shared table.
    pub(super) fn add(&mut self, part: Option<&str>, series: TraceSeries) {
        let offset =
            u32::try_from(self.voices.len()).expect("the trace limit keeps voice indices small");
        self.voices
            .extend(series.voices.into_iter().map(|voice| FileVoice {
                part: part.map(str::to_owned),
                voice,
            }));
        self.signals
            .extend(series.signals.into_iter().map(|signal| {
                let voices = (signal.descriptor.scope == TraceScope::Voice)
                    .then(|| signal.voices.iter().map(|voice| voice + offset).collect());
                FileSignal {
                    part: part.map(str::to_owned),
                    descriptor: signal.descriptor,
                    frames: signal.frames,
                    voices,
                    values: signal.values,
                }
            }));
    }

    /// Write the file under a temporary name until the render succeeds.
    pub(super) fn write_pending(&self) -> Result<PendingOutput, CliFailure> {
        let pending = PendingOutput::create(&self.path, OutputKind::Trace)?;
        let write = || -> std::io::Result<()> {
            let mut writer = std::io::BufWriter::new(std::fs::File::create(pending.path())?);
            serde_json::to_writer(&mut writer, self)?;
            writer.flush()
        };
        write().map_err(|error| OutputKind::Trace.failure(&self.path, &error))?;
        Ok(pending)
    }
}
