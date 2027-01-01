use std::sync::Arc;

use crossbeam_queue::ArrayQueue;
use parking_lot::Mutex;
use sonalloy_core::{CompileContext, compile_instrument};
use sonalloy_runtime::InstrumentRuntime;
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::process::{ProcessError, ProcessSpec};
use sonalloy_schema::definition::InstrumentDefinition;
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode};
use sonalloy_schema::parameter::{ParameterHandle, ParameterOwner};

use crate::params::{InstrumentSource, PluginParams};

const OUTPUT_CHANNELS: usize = 2;

/// Audio configuration chosen by the host for one activation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StreamFormat {
    pub(crate) sample_rate: f64,
    pub(crate) max_block_size: usize,
}

/// A runtime that is ready to process audio.
pub(crate) struct PreparedInstrument {
    pub(crate) runtime: InstrumentRuntime,
    /// Macro parameters in definition order.
    pub(crate) macros: Box<[ParameterHandle]>,
}

/// Compiles the selected instrument on the control side and exchanges runtimes with the audio
/// thread.
///
/// The audio thread only touches the lock-free queues. Runtimes are always created and destroyed on
/// the control side.
pub(crate) struct InstrumentLoader {
    params: Arc<PluginParams>,
    control: Mutex<ControlState>,
    report: Mutex<LoadReport>,
    /// Latest prepared instrument, or `None` when the instrument was removed.
    ready: ArrayQueue<Option<Box<PreparedInstrument>>>,
    retired: ArrayQueue<Box<PreparedInstrument>>,
    faults: ArrayQueue<ProcessError>,
}

#[derive(Default)]
struct ControlState {
    format: Option<StreamFormat>,
    /// Revision last handled for `format`, whether or not it compiled.
    handled_revision: Option<u64>,
    compiled: Option<CompiledSource>,
}

/// Compilation result retained so that reactivating the stream does not decode assets again.
struct CompiledSource {
    revision: u64,
    sample_rate: f64,
    instrument: Arc<CompiledInstrument>,
}

/// Load state shown to the user.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoadReport {
    pub(crate) loading: bool,
    /// Instrument that is currently playable.
    pub(crate) instrument: Option<Arc<CompiledInstrument>>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl InstrumentLoader {
    pub(crate) fn new(params: Arc<PluginParams>) -> Self {
        Self {
            params,
            control: Mutex::default(),
            report: Mutex::default(),
            ready: ArrayQueue::new(1),
            retired: ArrayQueue::new(1),
            faults: ArrayQueue::new(1),
        }
    }

    /// Set the audio configuration. The next [`load`](Self::load) prepares the selected instrument
    /// for it, even if the same instrument was already loaded.
    pub(crate) fn set_format(&self, format: StreamFormat) {
        let mut control = self.control.lock();
        control.format = Some(format);
        control.handled_revision = None;
        *self.report.lock() = LoadReport::default();
    }

    /// Prepare the selected instrument unless its current revision was already handled.
    ///
    /// On failure, the instrument that is already playing stays in place.
    pub(crate) fn load(&self) {
        let mut control = self.control.lock();
        let Some(format) = control.format else {
            return;
        };
        let (revision, source) = self.params.instrument.snapshot();
        if control.handled_revision == Some(revision) {
            return;
        }
        control.handled_revision = Some(revision);
        self.report.lock().loading = true;

        let report = match source
            .map(|source| control.prepare(revision, &source, format))
            .transpose()
        {
            Ok(prepared) => {
                let instrument = prepared
                    .as_ref()
                    .map(|prepared| Arc::clone(prepared.runtime.compiled()));
                self.ready.force_push(prepared);
                // A failure of the replaced instrument does not apply to the new one.
                self.faults.pop();
                LoadReport {
                    loading: false,
                    diagnostics: instrument
                        .as_ref()
                        .map_or_else(Vec::new, |instrument| instrument.diagnostics.to_vec()),
                    instrument,
                }
            }
            Err(diagnostics) => LoadReport {
                loading: false,
                instrument: self.report.lock().instrument.clone(),
                diagnostics,
            },
        };
        *self.report.lock() = report;
    }

    /// Destroy an instrument that the audio thread has stopped using.
    pub(crate) fn release_retired(&self) {
        drop(self.retired.pop());
    }

    /// Exchange the playing instrument for a newly prepared one without blocking. Returns whether
    /// `active` was replaced; a replaced instrument then waits for
    /// [`release_retired`](Self::release_retired).
    pub(crate) fn exchange(&self, active: &mut Option<Box<PreparedInstrument>>) -> bool {
        if self.retired.is_full() {
            return false;
        }
        let Some(ready) = self.ready.pop() else {
            return false;
        };
        if let Some(old) = std::mem::replace(active, ready) {
            // The audio thread is the only producer, so the slot checked above is still free.
            let _ = self.retired.push(old);
        }
        true
    }

    /// Record a runtime failure from the audio thread without blocking.
    pub(crate) fn record_fault(&self, error: ProcessError) {
        self.faults.force_push(error);
    }

    /// Return the current load state, including any failure raised during playback.
    pub(crate) fn report(&self) -> LoadReport {
        let mut report = self.report.lock();
        if let Some(error) = self.faults.pop() {
            report.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ProcessError,
                    "playback stopped; reload the instrument to continue",
                )
                .with_detail(error.to_string()),
            );
        }
        report.clone()
    }
}

impl ControlState {
    fn prepare(
        &mut self,
        revision: u64,
        source: &InstrumentSource,
        format: StreamFormat,
    ) -> Result<Box<PreparedInstrument>, Vec<Diagnostic>> {
        let instrument = self.compile(revision, source, format)?;
        let spec = process_spec(format, instrument.required_input_channels())?;
        let macros = instrument
            .parameters()
            .iter()
            .enumerate()
            .filter(|(_, parameter)| matches!(parameter.owner, ParameterOwner::Macro { .. }))
            .map(|(index, _)| ParameterHandle::new(index))
            .collect();
        let mut runtime = instrument.instantiate();
        runtime
            .prepare(spec)
            .and_then(|()| runtime.activate())
            .map_err(|error| vec![process_diagnostic(&error)])?;
        Ok(Box::new(PreparedInstrument { runtime, macros }))
    }

    fn compile(
        &mut self,
        revision: u64,
        source: &InstrumentSource,
        format: StreamFormat,
    ) -> Result<Arc<CompiledInstrument>, Vec<Diagnostic>> {
        if let Some(compiled) = self.compiled.as_ref().filter(|compiled| {
            compiled.revision == revision
                && compiled.sample_rate.to_bits() == format.sample_rate.to_bits()
        }) {
            return Ok(Arc::clone(&compiled.instrument));
        }
        let definition = InstrumentDefinition::from_json(&source.definition)
            .map_err(|diagnostic| vec![diagnostic])?;
        let result = compile_instrument(
            &definition,
            &CompileContext {
                definition_base_dir: source.base_dir(),
                process_spec: process_spec(format, definition.required_input_channels())?,
            },
        );
        let instrument = result.instrument.ok_or(result.diagnostics)?;
        self.compiled = Some(CompiledSource {
            revision,
            sample_rate: format.sample_rate,
            instrument: Arc::clone(&instrument),
        });
        Ok(instrument)
    }
}

fn process_spec(
    format: StreamFormat,
    input_channels: usize,
) -> Result<ProcessSpec, Vec<Diagnostic>> {
    ProcessSpec::new(
        format.sample_rate,
        format.max_block_size,
        input_channels,
        OUTPUT_CHANNELS,
    )
    .map_err(|error| vec![process_diagnostic(&error)])
}

fn process_diagnostic(error: &ProcessError) -> Diagnostic {
    Diagnostic::error(
        DiagnosticCode::ProcessError,
        "could not prepare the instrument for the host audio configuration",
    )
    .with_detail(error.to_string())
}
