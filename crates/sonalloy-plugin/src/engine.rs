use nice_plug::prelude::{NoteEvent, Transport};
use sonalloy_core::DEFAULT_TEMPO_BPM;
use sonalloy_runtime::RuntimeState;
use sonalloy_runtime::process::{
    DEFAULT_TIME_SIGNATURE, InstrumentProcessor, ProcessBlock, ProcessContext, ProcessError,
    ProcessEvent, ProcessEventKind, TimeSignature, TransportState,
};
use sonalloy_schema::definition::MAX_MACROS;

use crate::events::EventTranslator;
use crate::loader::{InstrumentLoader, PreparedInstrument, StreamFormat};

/// Events accepted in one block before the buffer has to grow. Note-offs must not be lost, so an
/// unusually dense block grows the buffer instead of dropping events.
pub(crate) const EVENT_CAPACITY: usize = 4096;

/// Audio-thread owner of the playing instrument.
pub(crate) struct Engine {
    instrument: Option<Box<PreparedInstrument>>,
    translator: EventTranslator,
    events: Vec<ProcessEvent>,
    /// Macro values already applied to the runtime.
    macros: [Option<f32>; MAX_MACROS],
    external: [Vec<f32>; 2],
}

impl Engine {
    pub(crate) fn new() -> Self {
        Self {
            instrument: None,
            translator: EventTranslator::new(),
            events: Vec::with_capacity(EVENT_CAPACITY),
            macros: [None; MAX_MACROS],
            external: [Vec::new(), Vec::new()],
        }
    }

    /// Allocate buffers for a new stream and drop the instrument prepared for the previous one.
    pub(crate) fn prepare(&mut self, format: StreamFormat) {
        self.instrument = None;
        for channel in &mut self.external {
            channel.resize(format.max_block_size, 0.0);
        }
    }

    /// Switch to the latest instrument prepared by `loader`. Returns whether it changed.
    pub(crate) fn exchange(&mut self, loader: &InstrumentLoader) -> bool {
        let exchanged = loader.exchange(&mut self.instrument);
        if exchanged {
            self.forget_performance();
        }
        exchanged
    }

    pub(crate) fn latency_frames(&self) -> usize {
        self.instrument.as_ref().map_or(0, |instrument| {
            instrument.runtime.compiled().reported_latency_frames()
        })
    }

    /// Return the instrument to its initial state.
    pub(crate) fn reset(&mut self) -> Result<(), ProcessError> {
        self.forget_performance();
        self.instrument
            .as_mut()
            .map_or(Ok(()), |instrument| instrument.runtime.reset())
    }

    fn forget_performance(&mut self) {
        self.translator.clear();
        self.macros = [None; MAX_MACROS];
    }

    /// Start a block by applying macro values that changed since the previous block.
    pub(crate) fn begin_block(&mut self, values: impl Iterator<Item = f32>) {
        self.events.clear();
        let Some(instrument) = self.instrument.as_ref() else {
            return;
        };
        let catalog_revision = instrument.runtime.compiled().parameter_catalog_revision();
        let targets = instrument.macros.iter().zip(&mut self.macros);
        for (value, (&parameter, applied)) in values.zip(targets) {
            if *applied == Some(value) {
                continue;
            }
            *applied = Some(value);
            self.events.push(ProcessEvent {
                sample_offset: 0,
                kind: ProcessEventKind::ParameterChange {
                    catalog_revision,
                    parameter,
                    normalized: value,
                },
            });
        }
    }

    /// Queue a host event for the current block of `frames` frames.
    pub(crate) fn push_event(&mut self, event: &NoteEvent<()>, frames: usize) {
        let earliest = self.events.last().map_or(0, |event| event.sample_offset);
        let sample_offset = (event.timing() as usize).min(frames - 1).max(earliest);
        let events = &mut self.events;
        self.translator.translate(event, |kind| {
            events.push(ProcessEvent {
                sample_offset,
                kind,
            });
        });
    }

    /// Render the queued events into `left` and `right`. The output is silent when no instrument is
    /// loaded or after a processing failure.
    pub(crate) fn render(
        &mut self,
        transport: &Transport,
        external: Option<&[&mut [f32]]>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        let frames = left.len();
        let Some(runtime) = self
            .instrument
            .as_mut()
            .map(|instrument| &mut instrument.runtime)
            .filter(|runtime| runtime.state() == RuntimeState::Active)
        else {
            left.fill(0.0);
            right.fill(0.0);
            return Ok(());
        };
        let input_channels = runtime.compiled().required_input_channels();
        let [external_left, external_right] = &mut self.external;
        let external_left = &mut external_left[..frames];
        let external_right = &mut external_right[..frames];
        if input_channels > 0 {
            copy_external_input(external, external_left, external_right);
            if input_channels == 1 {
                for (left, right) in external_left.iter_mut().zip(&*external_right) {
                    *left = f32::midpoint(*left, *right);
                }
            }
        }

        let context = process_context(transport, runtime.absolute_frame());
        runtime.process(ProcessBlock {
            frames,
            context,
            events: &self.events,
            input: &[&*external_left, &*external_right][..input_channels],
            output: &mut [left, right],
        })
    }
}

/// Copy the stereo sidechain bus. An unconnected bus is silent, and non-finite host samples are
/// muted because the runtime treats them as a fatal error.
fn copy_external_input(source: Option<&[&mut [f32]]>, left: &mut [f32], right: &mut [f32]) {
    let Some([source_left, source_right]) = source else {
        left.fill(0.0);
        right.fill(0.0);
        return;
    };
    for (source, target) in [(source_left, left), (source_right, right)] {
        for (source, target) in source.iter().zip(target) {
            *target = if source.is_finite() { *source } else { 0.0 };
        }
    }
}

/// Convert the host transport, replacing information the host does not provide with defaults.
/// Positions before the start of the song, such as a pre-roll, are clamped to zero.
fn process_context(transport: &Transport, absolute_frame: u64) -> ProcessContext {
    let time_signature = transport
        .time_sig_numerator
        .zip(transport.time_sig_denominator)
        .and_then(|(numerator, denominator)| {
            Some(TimeSignature {
                numerator: u16::try_from(numerator).ok()?,
                denominator: u16::try_from(denominator).ok()?,
            })
        })
        .filter(|signature| signature.is_valid())
        .unwrap_or(DEFAULT_TIME_SIGNATURE);
    let beats_per_bar = time_signature.beats_per_bar();
    let beats = transport.pos_beats().unwrap_or(0.0);
    let bar_position = transport
        .bar_number()
        .zip(transport.bar_start_pos_beats())
        .map_or(0.0, |(number, start)| {
            f64::from(number) + (beats - start) / beats_per_bar
        });
    ProcessContext {
        absolute_frame,
        tempo_bpm: transport
            .tempo
            .filter(|tempo| tempo.is_finite() && *tempo > 0.0)
            .unwrap_or(DEFAULT_TEMPO_BPM),
        beat_position: song_position(beats),
        bar_position: song_position(bar_position),
        time_signature,
        transport_state: if transport.playing {
            TransportState::Playing
        } else {
            TransportState::Stopped
        },
    }
}

fn song_position(position: f64) -> f64 {
    if position.is_finite() {
        position.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_transport_maps_to_musical_time() {
        let mut transport = Transport::new(48_000.0);
        transport.playing = true;
        transport.tempo = Some(90.0);
        transport.time_sig_numerator = Some(3);
        transport.time_sig_denominator = Some(4);
        transport.pos_beats = Some(7.5);
        transport.bar_start_pos_beats = Some(6.0);
        transport.bar_number = Some(2);

        let context = process_context(&transport, 64);

        assert_eq!(
            context,
            ProcessContext {
                absolute_frame: 64,
                tempo_bpm: 90.0,
                beat_position: 7.5,
                bar_position: 2.5,
                time_signature: TimeSignature {
                    numerator: 3,
                    denominator: 4,
                },
                transport_state: TransportState::Playing,
            }
        );
    }

    #[test]
    fn missing_or_invalid_transport_fields_use_valid_defaults() {
        let mut transport = Transport::new(48_000.0);
        transport.tempo = Some(0.0);
        transport.time_sig_numerator = Some(4);
        transport.time_sig_denominator = Some(3);
        transport.pos_beats = Some(-2.0);

        let context = process_context(&transport, 0);

        assert_eq!(
            context,
            ProcessContext {
                absolute_frame: 0,
                tempo_bpm: DEFAULT_TEMPO_BPM,
                beat_position: 0.0,
                bar_position: 0.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
                transport_state: TransportState::Stopped,
            }
        );
    }
}
