use serde::Serialize;

use super::signal::{TraceScope, TraceSignal, TraceSignalDescriptor, TraceSignalKind};
use crate::compiler::CompiledInstrument;
use crate::process::ProcessContext;
use crate::render::RenderError;
use crate::runtime::{InstrumentRuntime, TracedVoice};

/// Maximum number of values retained by one series trace.
pub const MAX_TRACE_SERIES_VALUES: usize = 10_000_000;

/// Columnar values of selected signals over a whole render.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceSeries {
    /// Regular observation period.
    pub every_frames: usize,
    /// Notes that sounded during the observed range, in order of appearance.
    pub voices: Vec<SeriesVoice>,
    /// Signals in request order.
    pub signals: Vec<SignalSeries>,
}

/// One note sounding on one voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SeriesVoice {
    /// Voice slot that first played the note.
    pub voice_index: usize,
    /// Frontend note identity.
    pub note_id: u64,
    /// MIDI note number.
    pub note_number: u8,
    /// MIDI velocity.
    pub velocity: u8,
    /// Frame at which the note started, or zero when it started before the observed range.
    pub start_frame: u64,
    /// First observed frame at which the note no longer sounded, or null at the end of the range.
    pub end_frame: Option<u64>,
}

/// Recorded values of one signal. Every column has the same length.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalSeries {
    /// Identity, unit, and scope of the signal.
    pub descriptor: TraceSignalDescriptor,
    /// Observation frames.
    pub frames: Vec<u64>,
    /// Indices into [`TraceSeries::voices`]; empty for an instrument-scoped signal.
    pub voices: Vec<u32>,
    /// Observed values.
    pub values: Vec<f32>,
}

/// Collects columnar values of selected signals.
pub(super) struct SeriesCollector {
    signals: Vec<TraceSignalKind>,
    start_frame: u64,
    value_count: usize,
    sounding: Vec<SoundingNote>,
    series: TraceSeries,
}

struct SoundingNote {
    note_id: u64,
    started_at_frame: u64,
    entry: u32,
    seen: bool,
}

impl SeriesCollector {
    pub(super) fn new(
        signals: &[TraceSignal],
        every_frames: usize,
        start_frame: u64,
        compiled: &CompiledInstrument,
    ) -> Self {
        Self {
            signals: signals.iter().map(|signal| signal.0).collect(),
            start_frame,
            value_count: 0,
            sounding: Vec::new(),
            series: TraceSeries {
                every_frames,
                voices: Vec::new(),
                signals: signals
                    .iter()
                    .map(|signal| SignalSeries {
                        descriptor: compiled.trace_signal_descriptor(*signal),
                        frames: Vec::new(),
                        voices: Vec::new(),
                        values: Vec::new(),
                    })
                    .collect(),
            },
        }
    }

    pub(super) fn observe(
        &mut self,
        runtime: &InstrumentRuntime,
        frame: u64,
        context: ProcessContext,
    ) -> Result<(), RenderError> {
        let process_error = |error| RenderError::ProcessAt {
            error,
            block_start_frame: context.absolute_frame,
        };
        for note in &mut self.sounding {
            note.seen = false;
        }
        for voice in runtime.traced_voices().map_err(process_error)? {
            let entry = self.note_entry(&voice);
            for (signal, column) in self.signals.iter().zip(&mut self.series.signals) {
                if column.descriptor.scope == TraceScope::Voice
                    && let Some(value) = runtime
                        .voice_signal_value(*signal, &voice, context)
                        .map_err(process_error)?
                {
                    column.frames.push(frame);
                    column.voices.push(entry);
                    column.values.push(value);
                    self.value_count += 1;
                }
            }
        }
        for (signal, column) in self.signals.iter().zip(&mut self.series.signals) {
            if column.descriptor.scope == TraceScope::Instrument {
                column.frames.push(frame);
                column.values.push(
                    runtime
                        .instrument_signal_value(*signal, context)
                        .map_err(process_error)?,
                );
                self.value_count += 1;
            }
        }
        let voices = &mut self.series.voices;
        self.sounding.retain(|note| {
            if !note.seen {
                voices[note.entry as usize].end_frame = Some(frame);
            }
            note.seen
        });
        check_limit(self.value_count)
    }

    /// Return the table index of the voice's note, adding the note when it is new.
    fn note_entry(&mut self, voice: &TracedVoice<'_>) -> u32 {
        if let Some(note) = self.sounding.iter_mut().find(|note| {
            note.note_id == voice.identity.note_id
                && note.started_at_frame == voice.started_at_frame
        }) {
            note.seen = true;
            return note.entry;
        }
        #[allow(clippy::cast_possible_truncation)]
        let entry = self.series.voices.len() as u32;
        self.series.voices.push(SeriesVoice {
            voice_index: voice.identity.index,
            note_id: voice.identity.note_id,
            note_number: voice.identity.note_number,
            velocity: voice.identity.velocity,
            start_frame: voice.started_at_frame.saturating_sub(self.start_frame),
            end_frame: None,
        });
        self.sounding.push(SoundingNote {
            note_id: voice.identity.note_id,
            started_at_frame: voice.started_at_frame,
            entry,
            seen: true,
        });
        entry
    }

    pub(super) fn finish(self) -> TraceSeries {
        self.series
    }
}

pub(super) fn check_limit(values: usize) -> Result<(), RenderError> {
    if values > MAX_TRACE_SERIES_VALUES {
        return Err(RenderError::TraceLimitExceeded {
            estimated: values,
            limit: MAX_TRACE_SERIES_VALUES,
        });
    }
    Ok(())
}
