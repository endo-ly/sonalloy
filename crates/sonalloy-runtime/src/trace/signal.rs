use serde::Serialize;
use thiserror::Error;

use crate::ir::{
    CompiledGenerator, CompiledInstrument, CompiledInstrumentSourceKind, CompiledSourceRef,
    CompiledVoiceSource, InstrumentSourceHandle, SourceHandle,
};
use sonalloy_schema::definition::LfoPhaseMode;
use sonalloy_schema::parameter::{ParameterHandle, ParameterOwner, ParameterUnit};

const VOICE_PITCH_ID: &str = "voice.pitch_hz";
const LAYER_PREFIX: &str = "layer.";
const LAYER_PITCH_SUFFIX: &str = ".pitch_hz";
const SOURCE_PREFIX: &str = "source.";

/// A resolved value that a series trace can record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceSignal(pub(crate) TraceSignalKind);

impl TraceSignal {
    /// Return the handle when the signal is a parameter.
    #[must_use]
    pub fn parameter(&self) -> Option<ParameterHandle> {
        match self.0 {
            TraceSignalKind::Parameter(handle) => Some(handle),
            TraceSignalKind::VoicePitch
            | TraceSignalKind::LayerPitch(_)
            | TraceSignalKind::Source(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TraceSignalKind {
    Parameter(ParameterHandle),
    VoicePitch,
    LayerPitch(usize),
    Source(CompiledSourceRef),
}

/// Owner of the values recorded for one signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceScope {
    /// Each sounding voice has its own value.
    Voice,
    /// The instrument has one value regardless of the sounding voices.
    Instrument,
}

/// Public metadata of one traceable signal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TraceSignalDescriptor {
    /// Identifier accepted by [`CompiledInstrument::trace_signal`].
    pub id: String,
    /// Unit of the recorded values.
    pub unit: ParameterUnit,
    /// Owner of the recorded values.
    pub scope: TraceScope,
}

/// Reason an identifier cannot be traced as a signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TraceSignalError {
    /// The identifier names neither a parameter nor an observation-only signal.
    #[error("trace id is not present in the compiled instrument")]
    NotFound,
    /// The layer's generator does not follow a pitch.
    #[error("the layer has no pitch to trace")]
    UnpitchedLayer,
    /// No route reads such a source, so the runtime has no value for it.
    #[error("no modulation route uses a source with this id; macros are traced as macro.<id>")]
    UnusedSource,
}

impl CompiledInstrument {
    /// Resolve a parameter or observation-only identifier for a series trace.
    ///
    /// # Errors
    ///
    /// Returns an error when the identifier is unknown, names the pitch of an unpitched layer, or
    /// names a source that no route uses.
    pub fn trace_signal(&self, id: &str) -> Result<TraceSignal, TraceSignalError> {
        if let Some(handle) = self.parameter_handle(id) {
            return Ok(TraceSignal(TraceSignalKind::Parameter(handle)));
        }
        if let Some(signal) = self
            .observation_signals()
            .find(|signal| self.trace_signal_descriptor(*signal).id == id)
        {
            return Ok(signal);
        }
        let names_layer_pitch = id
            .strip_prefix(LAYER_PREFIX)
            .and_then(|id| id.strip_suffix(LAYER_PITCH_SUFFIX))
            .is_some_and(|id| self.layers.iter().any(|layer| layer.id == id));
        Err(if names_layer_pitch {
            TraceSignalError::UnpitchedLayer
        } else if id.starts_with(SOURCE_PREFIX) {
            TraceSignalError::UnusedSource
        } else {
            TraceSignalError::NotFound
        })
    }

    /// Describe the signals that can be observed but are not controllable parameters.
    #[must_use]
    pub fn trace_signals(&self) -> Vec<TraceSignalDescriptor> {
        self.observation_signals()
            .map(|signal| self.trace_signal_descriptor(signal))
            .collect()
    }

    /// Describe a signal resolved from this instrument.
    ///
    /// # Panics
    ///
    /// Panics when the signal was resolved from another instrument.
    #[must_use]
    pub(crate) fn trace_signal_descriptor(&self, signal: TraceSignal) -> TraceSignalDescriptor {
        let (id, unit, scope) = match signal.0 {
            TraceSignalKind::Parameter(handle) => {
                let descriptor = self
                    .parameter_descriptor(handle)
                    .expect("trace signal belongs to this instrument");
                let scope = match descriptor.owner {
                    ParameterOwner::GlobalProcessor { .. } | ParameterOwner::Macro { .. } => {
                        TraceScope::Instrument
                    }
                    ParameterOwner::Layer { .. }
                    | ParameterOwner::LayerGenerator { .. }
                    | ParameterOwner::LayerProcessor { .. }
                    | ParameterOwner::VoiceProcessor { .. }
                    | ParameterOwner::VectorAxis { .. } => TraceScope::Voice,
                };
                (descriptor.id.clone(), descriptor.unit, scope)
            }
            TraceSignalKind::VoicePitch => (
                VOICE_PITCH_ID.to_owned(),
                ParameterUnit::Hertz,
                TraceScope::Voice,
            ),
            TraceSignalKind::LayerPitch(index) => (
                format!(
                    "{LAYER_PREFIX}{}{LAYER_PITCH_SUFFIX}",
                    self.layers[index].id
                ),
                ParameterUnit::Hertz,
                TraceScope::Voice,
            ),
            TraceSignalKind::Source(source) => {
                let (id, scope) = match source {
                    CompiledSourceRef::Voice(handle) => (
                        &self.sources[handle.index()].id,
                        if self.is_free_run_lfo(handle) {
                            TraceScope::Instrument
                        } else {
                            TraceScope::Voice
                        },
                    ),
                    CompiledSourceRef::Instrument(handle) => (
                        &self.instrument_sources[handle.index()].id,
                        TraceScope::Instrument,
                    ),
                };
                (
                    format!("{SOURCE_PREFIX}{id}"),
                    ParameterUnit::Normalized,
                    scope,
                )
            }
        };
        TraceSignalDescriptor { id, unit, scope }
    }

    /// Whether a voice source is an LFO whose phase is shared by the whole instrument.
    pub(crate) fn is_free_run_lfo(&self, handle: SourceHandle) -> bool {
        self.sources.get(handle.index()).is_some_and(|source| {
            matches!(&source.source, CompiledVoiceSource::Lfo(lfo)
                if lfo.phase_mode == LfoPhaseMode::FreeRun)
        })
    }

    fn observation_signals(&self) -> impl Iterator<Item = TraceSignal> {
        let layers = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, layer)| follows_pitch(&layer.generator))
            .map(|(index, _)| TraceSignalKind::LayerPitch(index));
        let voice_sources = self
            .used_voice_sources
            .iter()
            .enumerate()
            .filter(|(_, used)| **used)
            .map(|(index, _)| CompiledSourceRef::Voice(SourceHandle::new(index)));
        let instrument_sources = self
            .instrument_sources
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                !matches!(source.source, CompiledInstrumentSourceKind::Macro { .. })
            })
            .map(|(index, _)| CompiledSourceRef::Instrument(InstrumentSourceHandle::new(index)));
        std::iter::once(TraceSignalKind::VoicePitch)
            .chain(layers)
            .chain(
                voice_sources
                    .chain(instrument_sources)
                    .map(TraceSignalKind::Source),
            )
            .map(TraceSignal)
    }
}

fn follows_pitch(generator: &CompiledGenerator) -> bool {
    match generator {
        CompiledGenerator::Noise(_) => false,
        CompiledGenerator::Sample(sample) => sample.zones.iter().any(|zone| zone.pitch_tracking),
        CompiledGenerator::Oscillator(_)
        | CompiledGenerator::PhysicalString(_)
        | CompiledGenerator::Modal(_)
        | CompiledGenerator::Additive(_)
        | CompiledGenerator::Formant(_)
        | CompiledGenerator::Granular(_)
        | CompiledGenerator::WaveSequence(_)
        | CompiledGenerator::Wavetable(_)
        | CompiledGenerator::Spectral(_)
        | CompiledGenerator::OperatorModulation(_) => true,
    }
}
