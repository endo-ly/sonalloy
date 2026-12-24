use super::super::modulation::{EvaluatedParameterValue, apply_domain_sum_with_maximum};
use super::super::source::lfo_value;
use super::super::voice::{VoiceRuntime, VoiceState};
use super::{RuntimeGeneration, phase_fraction};
use crate::compiler::{
    CompiledInstrument, CompiledInstrumentSourceKind, CompiledRoute, CompiledSourceRef,
    CompiledVoiceSource, SourceHandle,
};
use crate::parameter::{ParameterDescriptor, ParameterHandle, ParameterOwner, ParameterScale};
use crate::process::{ProcessContext, ProcessError};
use crate::trace::{
    TraceContribution, TraceDepth, TraceObservation, TraceRoute, TraceScope, TraceSignal,
    TraceSignalKind, TraceVoice, TraceVoiceState,
};

use crate::runtime::modulation;

/// A sounding voice visible to a trace.
pub(crate) struct TracedVoice<'a> {
    pub(crate) identity: TraceVoice,
    pub(crate) started_at_frame: u64,
    runtime: &'a VoiceRuntime,
}

impl RuntimeGeneration {
    pub(super) fn traced_voices(&self) -> impl Iterator<Item = TracedVoice<'_>> {
        self.voices
            .iter()
            .chain(&self.drain_voices)
            .enumerate()
            .filter_map(|(index, voice)| {
                let (note_id, note_number, velocity, state) = voice.trace_identity()?;
                let state = match state {
                    VoiceState::Active => TraceVoiceState::Active,
                    VoiceState::Releasing => TraceVoiceState::Releasing,
                    VoiceState::FadingOut => TraceVoiceState::FadingOut,
                    VoiceState::Idle => return None,
                };
                Some(TracedVoice {
                    identity: TraceVoice {
                        index,
                        note_id,
                        note_number,
                        velocity,
                        state,
                    },
                    started_at_frame: voice.started_at_frame(),
                    runtime: voice,
                })
            })
    }

    pub(super) fn trace_parameter(
        &self,
        handle: ParameterHandle,
        frame: u64,
        context: ProcessContext,
        observations: &mut Vec<TraceObservation>,
    ) -> Result<(), ProcessError> {
        let descriptor = self.descriptor(handle)?;
        if self
            .compiled
            .trace_signal_descriptor(TraceSignal(TraceSignalKind::Parameter(handle)))
            .scope
            == TraceScope::Instrument
        {
            observations.push(self.trace_observation(handle, descriptor, frame, context, None)?);
            return Ok(());
        }
        for voice in self.traced_voices() {
            if self.voice_owns_parameter(voice.runtime, descriptor) {
                observations.push(self.trace_observation(
                    handle,
                    descriptor,
                    frame,
                    context,
                    Some(&voice),
                )?);
            }
        }
        Ok(())
    }

    pub(super) fn voice_signal_value(
        &self,
        signal: TraceSignalKind,
        voice: &TracedVoice<'_>,
        context: ProcessContext,
    ) -> Result<Option<f32>, ProcessError> {
        match signal {
            TraceSignalKind::Parameter(handle) => {
                if !self.voice_owns_parameter(voice.runtime, self.descriptor(handle)?) {
                    return Ok(None);
                }
                self.parameter_value(handle, context, Some(voice.runtime))
                    .map(Some)
            }
            TraceSignalKind::VoicePitch => Ok(Some(voice.runtime.pitch_hz())),
            TraceSignalKind::LayerPitch(index) => {
                let tuning = self
                    .compiled
                    .layers
                    .get(index)
                    .ok_or_else(ProcessError::invalid_state)?
                    .parameters
                    .tuning;
                let tuning = self.parameter_value(tuning, context, Some(voice.runtime))?;
                Ok(voice.runtime.layer_pitch_hz(index, tuning))
            }
            TraceSignalKind::Source(source) => self
                .source_value(source, context, Some(voice.runtime))
                .map(Some),
        }
    }

    pub(super) fn instrument_signal_value(
        &self,
        signal: TraceSignalKind,
        context: ProcessContext,
    ) -> Result<f32, ProcessError> {
        match signal {
            TraceSignalKind::Parameter(handle) => self.parameter_value(handle, context, None),
            TraceSignalKind::Source(source) => self.source_value(source, context, None),
            TraceSignalKind::VoicePitch | TraceSignalKind::LayerPitch(_) => {
                Err(ProcessError::invalid_state())
            }
        }
    }

    fn descriptor(&self, handle: ParameterHandle) -> Result<&ParameterDescriptor, ProcessError> {
        self.compiled
            .parameter_descriptor(handle)
            .ok_or(ProcessError::ParameterHandleOutOfRange {
                handle: handle.index(),
            })
    }

    /// Whether a voice-scoped parameter affects the voice, which excludes finished layers.
    fn voice_owns_parameter(&self, voice: &VoiceRuntime, descriptor: &ParameterDescriptor) -> bool {
        match descriptor.owner {
            ParameterOwner::Layer { definition_index }
            | ParameterOwner::LayerGenerator { definition_index }
            | ParameterOwner::LayerProcessor {
                definition_index, ..
            } => self
                .compiled
                .layers
                .iter()
                .position(|layer| layer.definition_index == definition_index)
                .is_some_and(|index| voice.trace_layer_active(index)),
            ParameterOwner::VoiceProcessor { .. }
            | ParameterOwner::GlobalProcessor { .. }
            | ParameterOwner::Macro { .. }
            | ParameterOwner::VectorAxis { .. } => true,
        }
    }

    fn parameter_value(
        &self,
        handle: ParameterHandle,
        context: ProcessContext,
        voice: Option<&VoiceRuntime>,
    ) -> Result<f32, ProcessError> {
        self.evaluate_parameter(handle, context, voice, |_, _, _| {})
            .map(|value| value.final_value)
    }

    /// Evaluate a parameter, reporting each route with its raw source value and contribution.
    fn evaluate_parameter(
        &self,
        handle: ParameterHandle,
        context: ProcessContext,
        voice: Option<&VoiceRuntime>,
        mut on_route: impl FnMut(&CompiledRoute, f32, f32),
    ) -> Result<EvaluatedParameterValue, ProcessError> {
        let base_normalized = self
            .parameter_states
            .get(handle.index())
            .ok_or_else(ProcessError::invalid_state)?
            .current();
        let mut domain_sum = 0.0;
        for route in self
            .compiled
            .routes_for_checked(handle)
            .ok_or_else(ProcessError::invalid_state)?
        {
            let raw = self.source_value(route.source, context, voice)?;
            let depth_multiplier = match route.depth_control {
                Some(handle) => self.trace_instrument_source(handle, context)?,
                None => 1.0,
            };
            let contribution =
                modulation::route_domain_delta(raw, route.depth, route.curve) * depth_multiplier;
            domain_sum += contribution;
            on_route(route, raw, contribution);
        }
        let effective_maximum = self
            .compiled
            .effective_parameter_maximum(handle)
            .ok_or_else(ProcessError::invalid_state)?;
        apply_domain_sum_with_maximum(
            self.descriptor(handle)?,
            base_normalized,
            domain_sum,
            effective_maximum,
        )
    }

    fn trace_observation(
        &self,
        handle: ParameterHandle,
        descriptor: &ParameterDescriptor,
        frame: u64,
        context: ProcessContext,
        voice: Option<&TracedVoice<'_>>,
    ) -> Result<TraceObservation, ProcessError> {
        let mut routes = Vec::new();
        let evaluated = self.evaluate_parameter(
            handle,
            context,
            voice.map(|voice| voice.runtime),
            |route, raw, contribution| {
                routes.push(TraceRoute {
                    source: trace_source_id(&self.compiled, route.source),
                    raw,
                    shaped: modulation::curve_value(raw, route.curve),
                    depth: TraceDepth {
                        value: route.depth,
                        unit: descriptor.modulation_unit(),
                    },
                    contribution: TraceContribution {
                        value: contribution,
                        unit: descriptor.modulation_unit(),
                        factor: (descriptor.scale == ParameterScale::Log2)
                            .then(|| 2.0_f32.powf(contribution)),
                    },
                });
            },
        )?;
        #[allow(clippy::cast_precision_loss)]
        let seconds = frame as f64 / self.compiled.process_sample_rate;
        let portamento_offset_cents = voice
            .filter(|_| {
                matches!(descriptor.owner, ParameterOwner::Layer { .. })
                    && descriptor.id.ends_with(".tuning")
            })
            .map(|voice| voice.runtime.portamento_offset_cents())
            .filter(|offset| offset.total_cmp(&0.0).is_ne());
        let effective_value = portamento_offset_cents.map(|offset| evaluated.final_value + offset);
        Ok(TraceObservation {
            frame,
            seconds,
            parameter: descriptor.id.clone(),
            unit: descriptor.unit,
            voice: voice.map(|voice| voice.identity),
            base: evaluated.base,
            routes,
            before_clamp: evaluated.unclamped,
            final_value: evaluated.final_value,
            clamped: evaluated.clamped,
            portamento_offset_cents,
            effective_value,
        })
    }

    fn source_value(
        &self,
        source: CompiledSourceRef,
        context: ProcessContext,
        voice: Option<&VoiceRuntime>,
    ) -> Result<f32, ProcessError> {
        match source {
            CompiledSourceRef::Voice(handle) => self
                .free_run_lfo_value(handle)
                .or_else(|| voice?.trace_source_value(&self.compiled, handle))
                .ok_or_else(ProcessError::invalid_state),
            CompiledSourceRef::Instrument(handle) => self.trace_instrument_source(handle, context),
        }
    }

    /// Return the shared value of a free-running LFO, or `None` for a source owned by voices.
    #[allow(clippy::cast_possible_truncation)]
    fn free_run_lfo_value(&self, handle: SourceHandle) -> Option<f32> {
        if !self.compiled.is_free_run_lfo(handle) {
            return None;
        }
        let CompiledVoiceSource::Lfo(lfo) = &self.compiled.sources.get(handle.index())?.source
        else {
            return None;
        };
        self.free_run_lfo_segments
            .get(handle.index())?
            .current()
            .or_else(|| {
                let phase = *self.free_run_lfo_phases.get(handle.index())?;
                Some(lfo_value(lfo.waveform, phase as f32))
            })
    }

    fn trace_instrument_source(
        &self,
        handle: crate::compiler::InstrumentSourceHandle,
        context: ProcessContext,
    ) -> Result<f32, ProcessError> {
        let source = self
            .compiled
            .instrument_sources
            .get(handle.index())
            .ok_or_else(ProcessError::invalid_state)?;
        Ok(match &source.source {
            CompiledInstrumentSourceKind::PitchBend => self.pitch_bend.current(),
            CompiledInstrumentSourceKind::ModWheel => self.mod_wheel.current(),
            CompiledInstrumentSourceKind::Aftertouch => self.aftertouch.current(),
            CompiledInstrumentSourceKind::Macro { parameter } => self
                .parameter_states
                .get(parameter.index())
                .ok_or_else(ProcessError::invalid_state)?
                .current(),
            CompiledInstrumentSourceKind::BeatPhase => phase_fraction(context.beat_position),
            CompiledInstrumentSourceKind::BarPhase => phase_fraction(context.bar_position),
            CompiledInstrumentSourceKind::EnvelopeFollower(_) => self
                .instrument_source_states
                .get(handle.index())
                .and_then(Option::as_ref)
                .ok_or_else(ProcessError::invalid_state)?
                .value(),
        })
    }
}

fn trace_source_id(compiled: &CompiledInstrument, source: CompiledSourceRef) -> String {
    match source {
        CompiledSourceRef::Voice(handle) => compiled
            .sources
            .get(handle.index())
            .map_or_else(|| "unknown".to_owned(), |source| source.id.clone()),
        CompiledSourceRef::Instrument(handle) => {
            compiled.instrument_sources.get(handle.index()).map_or_else(
                || "unknown".to_owned(),
                |source| match &source.source {
                    CompiledInstrumentSourceKind::PitchBend => "pitch_bend".to_owned(),
                    CompiledInstrumentSourceKind::ModWheel => "mod_wheel".to_owned(),
                    CompiledInstrumentSourceKind::Aftertouch => "aftertouch".to_owned(),
                    CompiledInstrumentSourceKind::Macro { parameter } => compiled
                        .parameter_descriptor(*parameter)
                        .map_or_else(|| "unknown".to_owned(), |descriptor| descriptor.id.clone()),
                    CompiledInstrumentSourceKind::BeatPhase => "transport_beat_phase".to_owned(),
                    CompiledInstrumentSourceKind::BarPhase => "transport_bar_phase".to_owned(),
                    CompiledInstrumentSourceKind::EnvelopeFollower(_) => source.id.clone(),
                },
            )
        }
    }
}
