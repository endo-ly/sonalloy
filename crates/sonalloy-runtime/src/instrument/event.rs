use std::sync::Arc;

use super::super::smoothing::{rounded_frame_count, settling_tau};
use super::super::voice::{NoteRequest, PreparedLayerSelection, VoiceRuntime, VoiceState};
use super::{
    CONTROL_SMOOTHING_TAU_SECONDS, HeldNote, MAX_MONOPHONIC_HELD_NOTES, RuntimeGeneration,
    STEAL_FADE_OUT_SECONDS,
};
use crate::ir::{
    CompiledChokeGroups, CompiledGenerator, CompiledPerformanceMode, CompiledSampleZone,
};
use crate::process::{ProcessError, ProcessEventKind};
use sonalloy_schema::definition::LayerTriggerEvent;

impl RuntimeGeneration {
    /// Apply one event at an absolute frame.
    ///
    /// # Errors
    ///
    /// Returns an error when the event is invalid for this runtime state.
    pub fn apply_event(
        &mut self,
        event: ProcessEventKind,
        absolute_frame: u64,
        accept_note_ons: bool,
        accept_parameter_changes: bool,
    ) -> Result<(), ProcessError> {
        let spec = self.spec.ok_or(ProcessError::NotPrepared)?;
        match event {
            ProcessEventKind::NoteOn {
                note_id,
                note_number,
                velocity,
            } => {
                if !accept_note_ons {
                    return Ok(());
                }
                let request = NoteRequest::new(note_id, note_number, velocity, absolute_frame);
                match self.compiled.performance.mode {
                    CompiledPerformanceMode::Polyphonic { choke_groups, .. } => {
                        self.apply_polyphonic_note_on(request, spec.sample_rate, choke_groups)?;
                    }
                    CompiledPerformanceMode::Monophonic { .. } => {
                        self.apply_monophonic_note_on(request)?;
                    }
                }
            }
            ProcessEventKind::NoteOff { note_id } => {
                if matches!(
                    self.compiled.performance.mode,
                    CompiledPerformanceMode::Monophonic { .. }
                ) {
                    self.apply_monophonic_note_off(note_id)?;
                } else {
                    for voice in &mut self.voices {
                        voice.release_note(&self.compiled, note_id, self.sustain_down)?;
                    }
                }
            }
            ProcessEventKind::SustainPedal { down } => {
                if self.sustain_down == down {
                    return Ok(());
                }
                self.sustain_down = down;
                if !down {
                    for voice in &mut self.voices {
                        voice.release_sustain(&self.compiled)?;
                    }
                }
            }
            ProcessEventKind::ParameterChange { .. } | ProcessEventKind::ParameterRamp { .. } => {
                self.apply_parameter_event(event, accept_parameter_changes)?;
            }
            ProcessEventKind::PitchBend { value } => {
                self.pitch_bend.set_target_tau(
                    value,
                    CONTROL_SMOOTHING_TAU_SECONDS,
                    spec.sample_rate,
                );
            }
            ProcessEventKind::ModWheel { value } => {
                self.mod_wheel.set_target_tau(
                    value,
                    CONTROL_SMOOTHING_TAU_SECONDS,
                    spec.sample_rate,
                );
            }
            ProcessEventKind::Aftertouch { value } => {
                self.aftertouch.set_target_tau(
                    value,
                    CONTROL_SMOOTHING_TAU_SECONDS,
                    spec.sample_rate,
                );
            }
        }
        Ok(())
    }

    fn apply_parameter_event(
        &mut self,
        event: ProcessEventKind,
        accept: bool,
    ) -> Result<(), ProcessError> {
        if !accept {
            return Ok(());
        }
        let (ProcessEventKind::ParameterChange {
            catalog_revision: revision,
            parameter,
            ..
        }
        | ProcessEventKind::ParameterRamp {
            catalog_revision: revision,
            parameter,
            ..
        }) = event
        else {
            return Err(ProcessError::invalid_state());
        };
        if revision != self.compiled.parameter_catalog_revision() {
            return Ok(());
        }
        let descriptor = self.compiled.parameter_descriptor(parameter).ok_or(
            ProcessError::ParameterHandleOutOfRange {
                handle: parameter.index(),
            },
        )?;
        let sample_rate = self.spec.ok_or(ProcessError::NotPrepared)?.sample_rate;
        let tau_seconds = settling_tau(f64::from(descriptor.smoothing_seconds));
        let state = self
            .parameter_states
            .get_mut(parameter.index())
            .ok_or_else(ProcessError::invalid_state)?;
        match event {
            ProcessEventKind::ParameterChange { normalized, .. } => {
                state.set_target_tau(normalized, tau_seconds, sample_rate);
            }
            ProcessEventKind::ParameterRamp {
                from_normalized,
                to_normalized,
                duration_frames,
                ..
            } => state.start_ramp(
                from_normalized,
                to_normalized,
                duration_frames,
                tau_seconds,
                sample_rate,
            ),
            _ => return Err(ProcessError::invalid_state()),
        }
        Ok(())
    }

    fn apply_polyphonic_note_on(
        &mut self,
        request: NoteRequest,
        sample_rate: f64,
        choke_groups: CompiledChokeGroups,
    ) -> Result<(), ProcessError> {
        if !self.prepare_note_request(request)? {
            return Ok(());
        }
        let fade_frames = rounded_frame_count(sample_rate * STEAL_FADE_OUT_SECONDS);
        let voice_index = self
            .choke_voice_index(choke_groups, request.note_number, fade_frames)
            .unwrap_or_else(|| self.select_voice());
        self.choke_selected_layers(fade_frames);
        self.activate_or_steal(voice_index, request, fade_frames)
    }

    fn activate_or_steal(
        &mut self,
        voice_index: usize,
        request: NoteRequest,
        fade_frames: usize,
    ) -> Result<(), ProcessError> {
        if self.voices[voice_index].state() != VoiceState::Idle {
            let drain_index = select_drain_slot(&self.drain_voices);
            self.drain_voices[drain_index].reset_to_idle(&self.compiled);
            std::mem::swap(
                &mut self.voices[voice_index],
                &mut self.drain_voices[drain_index],
            );
            self.voices[voice_index].carry_over_free_run_phases(&self.drain_voices[drain_index])?;
            self.drain_voices[drain_index].start_drain_fade(fade_frames);
        }
        self.voices[voice_index].start_note(&self.compiled, request, &self.note_layer_selection)
    }

    fn choke_voice_index(
        &mut self,
        choke_groups: CompiledChokeGroups,
        note_number: u8,
        fade_frames: usize,
    ) -> Option<usize> {
        let group = choke_groups.group_of(note_number)?;
        let is_choked = |key| choke_groups.group_of(key) == Some(group);
        let mut choked_voice_index = None;
        for (index, voice) in self.voices.iter_mut().enumerate() {
            if voice.choke(is_choked, fade_frames) && choked_voice_index.is_none() {
                choked_voice_index = Some(index);
            }
        }
        choked_voice_index
    }

    fn apply_monophonic_note_on(&mut self, request: NoteRequest) -> Result<(), ProcessError> {
        if self
            .held_notes
            .iter()
            .any(|note| note.note_id == request.note_id)
        {
            return Err(ProcessError::DuplicateNoteId {
                note_id: request.note_id,
            });
        }
        if self.held_notes.len() >= MAX_MONOPHONIC_HELD_NOTES {
            return Err(ProcessError::MonophonicHeldNoteLimitExceeded {
                limit: MAX_MONOPHONIC_HELD_NOTES,
            });
        }
        let connected = !self.held_notes.is_empty();
        self.held_notes.push(HeldNote {
            note_id: request.note_id,
            note_number: request.note_number,
            velocity: request.velocity,
        });
        if !self.note_has_triggerable_layer(request) {
            self.held_notes.pop();
            return Ok(());
        }
        let CompiledPerformanceMode::Monophonic {
            legato,
            portamento_frames,
        } = self.compiled.performance.mode
        else {
            return Err(ProcessError::invalid_state());
        };
        if connected
            && legato
            && self
                .voices
                .first()
                .is_some_and(|voice| voice.state() == VoiceState::Active)
        {
            self.voices
                .get_mut(0)
                .ok_or_else(ProcessError::invalid_state)?
                .transition_legato(&self.compiled, request, portamento_frames)?;
            return Ok(());
        }
        match self.prepare_note_request(request) {
            Ok(true) => {}
            Ok(false) => {
                self.held_notes.pop();
                return Ok(());
            }
            Err(error) => {
                self.held_notes.pop();
                return Err(error);
            }
        }
        let fade_frames = rounded_frame_count(
            self.spec.ok_or(ProcessError::NotPrepared)?.sample_rate * STEAL_FADE_OUT_SECONDS,
        );
        self.choke_selected_layers(fade_frames);
        let voice = self
            .voices
            .get_mut(0)
            .ok_or_else(ProcessError::invalid_state)?;
        if connected {
            voice.retrigger_monophonic(
                &self.compiled,
                request,
                &self.note_layer_selection,
                portamento_frames,
            )?;
        } else {
            self.activate_or_steal(0, request, fade_frames)?;
        }
        Ok(())
    }

    fn apply_monophonic_note_off(
        &mut self,
        note_id: crate::process::NoteId,
    ) -> Result<(), ProcessError> {
        let Some(index) = self
            .held_notes
            .iter()
            .position(|note| note.note_id == note_id)
        else {
            return Ok(());
        };
        let was_current = index + 1 == self.held_notes.len();
        self.held_notes.remove(index);
        if !was_current {
            return Ok(());
        }
        let CompiledPerformanceMode::Monophonic {
            legato,
            portamento_frames,
        } = self.compiled.performance.mode
        else {
            return Err(ProcessError::invalid_state());
        };
        if let Some(note) = self.held_notes.last().copied() {
            let request = NoteRequest::new(
                note.note_id,
                note.note_number,
                note.velocity,
                self.absolute_frame,
            );
            if legato
                && self
                    .voices
                    .first()
                    .is_some_and(|voice| voice.state() == VoiceState::Active)
            {
                self.voices
                    .get_mut(0)
                    .ok_or_else(ProcessError::invalid_state)?
                    .transition_legato(&self.compiled, request, portamento_frames)?;
            } else if self.prepare_note_request(request)? {
                self.voices
                    .get_mut(0)
                    .ok_or_else(ProcessError::invalid_state)?
                    .retrigger_monophonic(
                        &self.compiled,
                        request,
                        &self.note_layer_selection,
                        portamento_frames,
                    )?;
            }
        } else {
            self.voices
                .get_mut(0)
                .ok_or_else(ProcessError::invalid_state)?
                .release_note(&self.compiled, note_id, self.sustain_down)?;
        }
        Ok(())
    }

    fn note_has_triggerable_layer(&self, note: NoteRequest) -> bool {
        self.compiled.layers.iter().any(|layer| {
            layer.trigger.matches(note.note_number, note.velocity) && layer.generator.is_available()
        })
    }

    fn choke_selected_layers(&mut self, frames: usize) {
        for (layer, selection) in self.compiled.layers.iter().zip(&self.note_layer_selection) {
            if !matches!(selection, PreparedLayerSelection::Active { .. }) {
                continue;
            }
            if let Some(group) = layer.choke_group {
                for voice in &mut self.voices {
                    voice.choke_group(&self.compiled, group, frames.max(1));
                }
            }
        }
    }

    fn select_voice(&self) -> usize {
        if let Some((index, _)) = self
            .voices
            .iter()
            .enumerate()
            .find(|(_, voice)| voice.state() == VoiceState::Idle)
        {
            return index;
        }
        if let Some((index, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, voice)| voice.state() == VoiceState::Releasing)
            .min_by(|(_, left), (_, right)| {
                left.estimated_level().total_cmp(&right.estimated_level())
            })
        {
            return index;
        }
        if let Some((index, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, voice)| voice.state() == VoiceState::Active)
            .min_by_key(|(_, voice)| voice.started_at_frame())
        {
            return index;
        }
        self.voices
            .iter()
            .enumerate()
            .min_by_key(|(_, voice)| voice.started_at_frame())
            .map_or(0, |(index, _)| index)
    }

    fn prepare_note_request(&mut self, note: NoteRequest) -> Result<bool, ProcessError> {
        if self.note_layer_selection.len() != self.compiled.layers.len() {
            return Err(ProcessError::invalid_state());
        }
        self.note_layer_selection
            .fill(PreparedLayerSelection::Inactive);
        let mut can_trigger = false;
        let compiled = Arc::clone(&self.compiled);
        for (layer_index, layer) in compiled.layers.iter().enumerate() {
            if !layer.trigger.matches(note.note_number, note.velocity) {
                continue;
            }
            if !layer.generator.is_available() {
                continue;
            }
            match &layer.generator {
                CompiledGenerator::Oscillator(_)
                | CompiledGenerator::Noise(_)
                | CompiledGenerator::PhysicalString(_)
                | CompiledGenerator::Modal(_)
                | CompiledGenerator::Additive(_)
                | CompiledGenerator::Formant(_)
                | CompiledGenerator::Granular(_)
                | CompiledGenerator::WaveSequence(_)
                | CompiledGenerator::Wavetable(_)
                | CompiledGenerator::Spectral(_)
                | CompiledGenerator::OperatorModulation(_) => {
                    *self
                        .note_layer_selection
                        .get_mut(layer_index)
                        .ok_or_else(ProcessError::invalid_state)? = match layer.trigger.event {
                        LayerTriggerEvent::NoteOn => {
                            PreparedLayerSelection::Active { sample_zone: None }
                        }
                        LayerTriggerEvent::NoteOff => {
                            PreparedLayerSelection::Armed { sample_zone: None }
                        }
                    };
                    can_trigger = true;
                }
                CompiledGenerator::Sample(sample) => {
                    if let Some(zone_index) = self.select_sample_zone(
                        layer_index,
                        sample,
                        note.note_number,
                        note.velocity,
                    )? {
                        *self
                            .note_layer_selection
                            .get_mut(layer_index)
                            .ok_or_else(ProcessError::invalid_state)? = match layer.trigger.event {
                            LayerTriggerEvent::NoteOn => PreparedLayerSelection::Active {
                                sample_zone: Some(zone_index),
                            },
                            LayerTriggerEvent::NoteOff => PreparedLayerSelection::Armed {
                                sample_zone: Some(zone_index),
                            },
                        };
                        can_trigger = true;
                    }
                }
            }
        }
        Ok(can_trigger)
    }

    fn select_sample_zone(
        &mut self,
        layer_index: usize,
        sample: &crate::ir::CompiledSample,
        note_number: u8,
        velocity: u8,
    ) -> Result<Option<usize>, ProcessError> {
        let Some((first_index, first_zone)) = sample
            .zones
            .iter()
            .enumerate()
            .find(|(_, zone)| zone_matches(zone, note_number, velocity))
        else {
            return Ok(None);
        };
        let Some(group_index) = first_zone.group else {
            return Ok(Some(first_index));
        };
        let group = sample
            .groups
            .get(group_index)
            .ok_or_else(ProcessError::invalid_state)?;
        let counter = self
            .round_robin_counters
            .get(layer_index)
            .and_then(|counters| counters.get(group_index))
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        let matching_count = group
            .enabled_member_zone_indices
            .iter()
            .filter(|index| {
                sample
                    .zones
                    .get(**index)
                    .is_some_and(|zone| zone_matches(zone, note_number, velocity))
            })
            .count();
        if matching_count == 0 {
            return Ok(None);
        }
        let divisor = u64::try_from(matching_count).map_err(|_| ProcessError::invalid_state())?;
        let selected_offset =
            usize::try_from(counter % divisor).map_err(|_| ProcessError::invalid_state())?;
        let selected = group
            .enabled_member_zone_indices
            .iter()
            .copied()
            .filter(|index| {
                sample
                    .zones
                    .get(*index)
                    .is_some_and(|zone| zone_matches(zone, note_number, velocity))
            })
            .nth(selected_offset)
            .ok_or_else(ProcessError::invalid_state)?;
        let next_counter = counter.wrapping_add(1);
        *self
            .round_robin_counters
            .get_mut(layer_index)
            .and_then(|counters| counters.get_mut(group_index))
            .ok_or_else(ProcessError::invalid_state)? = next_counter;
        Ok(Some(selected))
    }

    /// Validate parameter events against the compiled catalog and current state.
    ///
    /// # Errors
    ///
    /// Returns an error when an event is invalid for this runtime.
    pub fn validate_parameter_events(
        &self,
        events: &[crate::process::ProcessEvent],
        accept_parameter_changes: bool,
    ) -> Result<(), ProcessError> {
        if !accept_parameter_changes {
            return Ok(());
        }
        for event in events {
            let (catalog_revision, parameter, values) = match event.kind {
                ProcessEventKind::ParameterChange {
                    catalog_revision,
                    parameter,
                    normalized,
                } => (catalog_revision, parameter, [normalized; 2]),
                ProcessEventKind::ParameterRamp {
                    catalog_revision,
                    parameter,
                    from_normalized,
                    to_normalized,
                    ..
                } => (
                    catalog_revision,
                    parameter,
                    [from_normalized, to_normalized],
                ),
                _ => continue,
            };
            if catalog_revision != self.compiled.parameter_catalog_revision() {
                continue;
            }
            let descriptor = self.compiled.parameter_descriptor(parameter).ok_or(
                ProcessError::ParameterHandleOutOfRange {
                    handle: parameter.index(),
                },
            )?;
            for normalized in values {
                descriptor
                    .denormalize(normalized)
                    .map_err(|_| ProcessError::InvalidEventValue)?;
            }
        }
        Ok(())
    }
}

/// Pick an idle drain slot, or the drain that is closest to finishing its fade.
fn select_drain_slot(drains: &[VoiceRuntime]) -> usize {
    drains
        .iter()
        .position(|voice| voice.state() == VoiceState::Idle)
        .unwrap_or_else(|| {
            drains
                .iter()
                .enumerate()
                .min_by_key(|(_, voice)| voice.fade_out_remaining())
                .map(|(index, _)| index)
                .expect("the drain pool is allocated with at least one voice")
        })
}

fn zone_matches(zone: &CompiledSampleZone, note_number: u8, velocity: u8) -> bool {
    zone.is_enabled()
        && (zone.key_min..=zone.key_max).contains(&note_number)
        && (zone.velocity_min..=zone.velocity_max).contains(&velocity)
}
