use std::sync::Arc;

use crate::ir::{
    CompiledGenerator, CompiledInstrument, CompiledInstrumentSourceKind, CompiledLfo,
    CompiledProcessor, CompiledProcessorKind, CompiledSampleHold, CompiledStep,
    CompiledVoiceSource,
};
use crate::process::{
    InstrumentProcessor, ProcessBlock, ProcessContext, ProcessError, ProcessSpec, TransportState,
    clear_output,
};
use sonalloy_schema::definition::{LfoPhaseMode, LfoWaveform, ModulationRateUnit};

use super::external_audio::EnvelopeFollowerRuntime;
use super::external_audio::ExternalAudioBlock;
use super::modulation::{
    ParameterSpanValue, SharedParameterSpan, ValueSpan, evaluate_parameter_span, route_domain_delta,
};
use super::processor::{ProcessorTargetSpan, StereoProcessorChain};
use super::smoothing::{
    ExponentialSmoother, ParameterSmoother, frames_to_grid, rounded_frame_count,
};
use super::source::{ceil_boundary_frames, lfo_value, rate_per_second, triangle_boundary};
use super::stem::LayerStemCapture;
use super::voice::{PreparedLayerSelection, VoiceRuntime, VoiceState};
mod event;
mod lifecycle;
mod trace;
pub(crate) use trace::TracedVoice;

pub(super) use lifecycle::GLOBAL_DC_BLOCKER_CUTOFF_HZ;
pub use lifecycle::{
    GenerationId, InstrumentRuntime, MAX_LIVE_GENERATIONS, PrepareUpdateError,
    PreparedInstrumentUpdate, PublishError, PublishOutcome, ReactivationReason,
    ReclaimableRuntimeResource, ReclaimableRuntimeResourceKind, RuntimeState,
};

pub(crate) const CONTROL_SMOOTHING_TAU_SECONDS: f64 = 0.004;
pub const QUANTUM_FRAMES: usize = 32;
pub const SUB_QUANTUM_FRAMES: usize = 4;
const HIGH_RATE_LFO_THRESHOLD_HZ: f64 = 20.0;
const FAST_MOD_ENV_THRESHOLD_SECONDS: f64 = 0.010;
pub(crate) const STEAL_FADE_OUT_SECONDS: f64 = 0.005;
const MAX_MONOPHONIC_HELD_NOTES: usize = 128;

#[allow(clippy::cast_possible_truncation)]
fn phase_fraction(position: f64) -> f32 {
    position.fract() as f32
}

#[allow(clippy::cast_possible_truncation)]
fn phase_endpoint_fraction(position: f64) -> f32 {
    let nearest_integer = position.round();
    if position > 0.0 && (position - nearest_integer).abs() <= 1.0e-9 {
        1.0
    } else {
        position.fract() as f32
    }
}

fn phase_span(start: f64, end: f64) -> ValueSpan {
    ValueSpan::linear(phase_fraction(start), phase_endpoint_fraction(end))
}

#[derive(Debug, Clone, Copy)]
struct HeldNote {
    note_id: crate::process::NoteId,
    note_number: u8,
    velocity: u8,
}

/// Control quantum in effect until the next frame of its own grid.
///
/// Conditions that select the quantum can change between grid frames. Keeping the choice until
/// the grid makes it independent of how the host splits blocks. A tempo change invalidates the
/// cached quantum so tempo-synced modulation rates take effect immediately.
#[derive(Default)]
struct ControlQuantum {
    frames: usize,
    valid: std::ops::Range<u64>,
    tempo_bpm: f64,
}

#[derive(Debug, Clone, Copy)]
struct FreeRunLfoSegment {
    ahead_phase: f64,
    tempo_bpm: f64,
    start: f32,
    end: f32,
    length: usize,
    consumed: usize,
}

impl FreeRunLfoSegment {
    fn current(&self) -> f32 {
        if self.consumed == 0 {
            return self.start;
        }
        if self.consumed == self.length {
            return self.end;
        }
        #[allow(clippy::cast_precision_loss)]
        let position = self.consumed as f32 / self.length as f32;
        self.start + (self.end - self.start) * position
    }

    fn remaining(&self) -> usize {
        self.length - self.consumed
    }
}

/// Shared phase and active linear segment for one `free_run` LFO.
///
/// While a segment is open, `phase` remains at the segment's start so a mid-segment tempo
/// change commits only the consumed frames at the previous tempo before opening a fresh
/// segment at the new tempo.
#[derive(Debug, Clone, Copy)]
struct FreeRunLfoState {
    phase: f64,
    segment: Option<FreeRunLfoSegment>,
}

impl FreeRunLfoState {
    fn new(initial_phase: f64) -> Self {
        Self {
            phase: initial_phase,
            segment: None,
        }
    }

    fn reset(&mut self, initial_phase: f64) {
        self.phase = initial_phase;
        self.segment = None;
    }

    fn current_value(&self, waveform: LfoWaveform) -> f32 {
        self.segment.map_or_else(
            || {
                #[allow(clippy::cast_possible_truncation)]
                lfo_value(waveform, self.phase as f32)
            },
            |segment| segment.current(),
        )
    }

    fn frames_until_knot(
        &mut self,
        lfo: &CompiledLfo,
        used: bool,
        absolute: u64,
        sample_rate: f64,
        tempo_bpm: f64,
        remaining: usize,
    ) -> Result<usize, ProcessError> {
        self.follow_tempo(lfo, sample_rate, tempo_bpm)?;
        if let Some(segment) = self.segment {
            return Ok(segment.remaining().min(remaining));
        }
        let to_grid = frames_to_grid(absolute, free_run_lfo_grid(lfo, used, tempo_bpm));
        Ok(
            free_run_segment_length(self.phase, lfo, sample_rate, tempo_bpm, to_grid)
                .min(remaining),
        )
    }

    fn advance(
        &mut self,
        lfo: &CompiledLfo,
        used: bool,
        frames: usize,
        start_frame: u64,
        sample_rate: f64,
        tempo_bpm: f64,
    ) -> Result<ValueSpan, ProcessError> {
        self.follow_tempo(lfo, sample_rate, tempo_bpm)?;
        let mut segment = if let Some(segment) = self.segment.take() {
            segment
        } else {
            let to_grid = frames_to_grid(start_frame, free_run_lfo_grid(lfo, used, tempo_bpm));
            self.open_segment(lfo, to_grid, sample_rate, tempo_bpm)?
        };
        debug_assert!(frames <= segment.remaining());
        let start = segment.current();
        segment.consumed += frames;
        let end = segment.current();
        if segment.consumed == segment.length {
            self.phase = segment.ahead_phase;
        } else {
            self.segment = Some(segment);
        }
        Ok(ValueSpan::linear(start, end))
    }

    fn follow_tempo(
        &mut self,
        lfo: &CompiledLfo,
        sample_rate: f64,
        tempo_bpm: f64,
    ) -> Result<(), ProcessError> {
        if lfo.rate_unit == ModulationRateUnit::PerBeat
            && let Some(segment) = self.segment
            && segment.tempo_bpm.total_cmp(&tempo_bpm).is_ne()
        {
            self.phase = self.phase_after(lfo, segment.consumed, sample_rate, segment.tempo_bpm)?;
            self.segment = None;
        }
        Ok(())
    }

    fn phase_after(
        &self,
        lfo: &CompiledLfo,
        frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
    ) -> Result<f64, ProcessError> {
        #[allow(clippy::cast_precision_loss)]
        let advance =
            rate_per_second(lfo.rate, lfo.rate_unit, tempo_bpm) * frames as f64 / sample_rate;
        if !advance.is_finite() {
            return Err(ProcessError::InvalidMusicalTime);
        }
        Ok((self.phase + advance).fract())
    }

    fn open_segment(
        &self,
        lfo: &CompiledLfo,
        to_grid: usize,
        sample_rate: f64,
        tempo_bpm: f64,
    ) -> Result<FreeRunLfoSegment, ProcessError> {
        let length = free_run_segment_length(self.phase, lfo, sample_rate, tempo_bpm, to_grid);
        let ahead_phase = self.phase_after(lfo, length, sample_rate, tempo_bpm)?;
        #[allow(clippy::cast_possible_truncation)]
        let start = lfo_value(lfo.waveform, self.phase as f32);
        #[allow(clippy::cast_possible_truncation)]
        let end = lfo_value(lfo.waveform, ahead_phase as f32);
        Ok(FreeRunLfoSegment {
            ahead_phase,
            tempo_bpm,
            start,
            end,
            length,
            consumed: 0,
        })
    }
}

fn free_run_lfo_grid(lfo: &CompiledLfo, used: bool, tempo_bpm: f64) -> usize {
    if used && rate_per_second(lfo.rate, lfo.rate_unit, tempo_bpm) >= HIGH_RATE_LFO_THRESHOLD_HZ {
        SUB_QUANTUM_FRAMES
    } else {
        QUANTUM_FRAMES
    }
}

fn free_run_segment_length(
    phase: f64,
    lfo: &CompiledLfo,
    sample_rate: f64,
    tempo_bpm: f64,
    to_grid: usize,
) -> usize {
    if lfo.waveform == LfoWaveform::Triangle {
        return triangle_boundary(
            phase,
            lfo.rate,
            lfo.rate_unit,
            sample_rate,
            tempo_bpm,
            to_grid,
        )
        .unwrap_or(to_grid);
    }
    to_grid
}

pub struct RuntimeScratch {
    layer_mono: Vec<f32>,
    layer_left: Vec<f32>,
    layer_right: Vec<f32>,
    voice_left: Vec<f32>,
    voice_right: Vec<f32>,
    parameter_spans: Vec<ParameterSpanValue>,
    /// Instrument-source spans produced for the current block.
    pub instrument_source_spans: Vec<ParameterSpanValue>,
}

/// Voice and processor state for one immutable compiled instrument generation.
pub struct RuntimeGeneration {
    id: GenerationId,
    /// Immutable compiled configuration.
    pub compiled: Arc<CompiledInstrument>,
    /// Prepared voices.
    pub voices: Vec<VoiceRuntime>,
    /// Drain voices used for stealing and choke fades.
    pub drain_voices: Vec<VoiceRuntime>,
    /// Block scratch buffers.
    pub scratch: RuntimeScratch,
    /// Layer selection table prepared for note triggering.
    pub note_layer_selection: Vec<PreparedLayerSelection>,
    /// Per-parameter smoothers.
    pub parameter_states: Vec<ParameterSmoother>,
    pitch_bend: ExponentialSmoother,
    /// Shared modulation wheel smoother.
    pub mod_wheel: ExponentialSmoother,
    aftertouch: ExponentialSmoother,
    free_run_lfo_states: Vec<FreeRunLfoState>,
    quantum_triggers: QuantumTriggers,
    control_quantum: ControlQuantum,
    free_run_lfo_spans: Vec<Option<ValueSpan>>,
    sustain_down: bool,
    held_notes: Vec<HeldNote>,
    global_processors: Option<StereoProcessorChain>,
    /// Global processor target spans.
    pub global_targets: Vec<ProcessorTargetSpan>,
    round_robin_counters: Vec<Vec<u64>>,
    spec: Option<ProcessSpec>,
    /// Absolute frame position of the runtime.
    pub absolute_frame: u64,
    instrument_source_states: Vec<Option<EnvelopeFollowerRuntime>>,
    layer_stems: Option<LayerStemCapture>,
}

impl RuntimeGeneration {
    pub(crate) fn is_idle(&self) -> bool {
        self.held_notes.is_empty()
            && self
                .voices
                .iter()
                .chain(&self.drain_voices)
                .all(|voice| voice.state() == VoiceState::Idle)
    }

    pub(crate) fn process_global(
        &mut self,
        tempo_bpm: f64,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        self.global_processors
            .as_mut()
            .ok_or(ProcessError::NotPrepared)?
            .process(&self.global_targets, tempo_bpm, external, left, right)
    }

    pub(crate) fn take_global(&mut self) -> Option<StereoProcessorChain> {
        self.global_processors.take()
    }

    pub(crate) fn swap_global_processors(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.global_processors, &mut other.global_processors);
    }

    /// Create an unprepared runtime from a compiled instrument.
    #[must_use]
    pub fn new(compiled: Arc<CompiledInstrument>) -> Self {
        Self {
            id: GenerationId::initial(),
            compiled,
            voices: Vec::new(),
            drain_voices: Vec::new(),
            scratch: RuntimeScratch {
                layer_mono: Vec::new(),
                layer_left: Vec::new(),
                layer_right: Vec::new(),
                voice_left: Vec::new(),
                voice_right: Vec::new(),
                parameter_spans: Vec::new(),
                instrument_source_spans: Vec::new(),
            },
            note_layer_selection: Vec::new(),
            parameter_states: Vec::new(),
            pitch_bend: ExponentialSmoother::new(0.0),
            mod_wheel: ExponentialSmoother::new(0.0),
            aftertouch: ExponentialSmoother::new(0.0),
            free_run_lfo_states: Vec::new(),
            quantum_triggers: QuantumTriggers::default(),
            control_quantum: ControlQuantum::default(),
            free_run_lfo_spans: Vec::new(),
            sustain_down: false,
            held_notes: Vec::new(),
            global_processors: None,
            global_targets: Vec::new(),
            round_robin_counters: Vec::new(),
            spec: None,
            absolute_frame: 0,
            instrument_source_states: Vec::new(),
            layer_stems: None,
        }
    }

    /// Return the immutable compiled configuration used by this runtime.
    #[must_use]
    pub fn compiled(&self) -> &Arc<CompiledInstrument> {
        &self.compiled
    }

    pub(crate) fn generation_id(&self) -> GenerationId {
        self.id
    }

    pub(crate) fn inherit_performance_controls(&mut self, previous: &Self) {
        self.pitch_bend = previous.pitch_bend;
        self.mod_wheel = previous.mod_wheel;
        self.aftertouch = previous.aftertouch;
        self.sustain_down = previous.sustain_down;
    }

    pub(crate) fn contains_note_id(&self, note_id: crate::process::NoteId) -> bool {
        self.held_notes.iter().any(|note| note.note_id == note_id)
            || self
                .voices
                .iter()
                .chain(&self.drain_voices)
                .any(|voice| voice.contains_note_id(note_id))
    }

    pub(crate) fn reset_for_runtime(&mut self) -> Result<(), ProcessError> {
        <Self as InstrumentProcessor>::reset(self)
    }

    /// Return the number of prepared voices.
    #[must_use]
    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Return one voice state for diagnostics and tests.
    #[must_use]
    pub fn voice_state(&self, index: usize) -> Option<VoiceState> {
        self.voices.get(index).map(VoiceRuntime::state)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_range(
        voices: &mut [VoiceRuntime],
        drain_voices: &mut [VoiceRuntime],
        compiled: &CompiledInstrument,
        layer_mono: &mut [f32],
        layer_left: &mut [f32],
        layer_right: &mut [f32],
        voice_left: &mut [f32],
        voice_right: &mut [f32],
        output: &mut [&mut [f32]],
        start: usize,
        end: usize,
        absolute_frame: u64,
        quantum_frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
        free_run_lfo_spans: &[Option<ValueSpan>],
        shared: SharedParameterSpan<'_>,
        mut layer_stems: Option<&mut LayerStemCapture>,
    ) -> Result<(), ProcessError> {
        if start >= end {
            return Ok(());
        }
        let frames = end - start;
        if output.len() < 2 {
            return Err(ProcessError::invalid_state());
        }
        let (left_channels, right_channels) = output.split_at_mut(1);
        let left = left_channels
            .first_mut()
            .and_then(|channel| channel.get_mut(start..end))
            .ok_or_else(ProcessError::invalid_state)?;
        let right = right_channels
            .first_mut()
            .and_then(|channel| channel.get_mut(start..end))
            .ok_or_else(ProcessError::invalid_state)?;
        let mut render_voices = |voices: &mut [VoiceRuntime]| -> Result<(), ProcessError> {
            for voice in voices {
                if voice.state() == VoiceState::Idle {
                    continue;
                }
                voice.render_span(
                    frames,
                    absolute_frame,
                    quantum_frames,
                    sample_rate,
                    tempo_bpm,
                    compiled,
                    shared,
                    free_run_lfo_spans,
                    &mut layer_mono[..frames],
                    &mut layer_left[..frames],
                    &mut layer_right[..frames],
                    &mut voice_left[..frames],
                    &mut voice_right[..frames],
                    layer_stems.as_deref_mut(),
                )?;
                for index in 0..frames {
                    left[index] += voice_left[index];
                    right[index] += voice_right[index];
                }
            }
            Ok(())
        };
        render_voices(voices)?;
        render_voices(drain_voices)?;
        let headroom = compiled.performance.polyphony_headroom_gain;
        if headroom.total_cmp(&1.0).is_ne() {
            for index in 0..frames {
                left[index] *= headroom;
                right[index] *= headroom;
            }
        }
        Ok(())
    }

    pub(crate) fn validate_process_block(
        &self,
        block: &ProcessBlock<'_>,
        accept_parameter_changes: bool,
    ) -> Result<(), ProcessError> {
        let spec = self.spec.ok_or(ProcessError::NotPrepared)?;
        block.validate_for(spec)?;
        self.validate_parameter_events(block.events, accept_parameter_changes)?;
        if block.context.absolute_frame != self.absolute_frame {
            return Err(ProcessError::ContextDiscontinuity {
                received: block.context.absolute_frame,
                expected: self.absolute_frame,
            });
        }
        Ok(())
    }

    /// Return the end frame of the next control span within a block.
    ///
    /// # Errors
    ///
    /// Returns an error when the block context is invalid.
    pub fn next_span_end(
        &mut self,
        block: &ProcessBlock<'_>,
        cursor: usize,
        event_index: usize,
    ) -> Result<usize, ProcessError> {
        let spec = self.spec.ok_or(ProcessError::NotPrepared)?;
        let mut end = block.frames;
        if let Some(next_event) = block.events.get(event_index) {
            end = end.min(next_event.sample_offset);
        }
        let absolute = block
            .context
            .absolute_frame
            .checked_add(cursor as u64)
            .ok_or(ProcessError::FrameOverflow)?;
        if !self.control_quantum.valid.contains(&absolute)
            || self
                .control_quantum
                .tempo_bpm
                .total_cmp(&block.context.tempo_bpm)
                .is_ne()
        {
            let frames = self.active_quantum_frames(
                block.context.tempo_bpm,
                spec.sample_rate,
                !block.input.is_empty(),
            );
            let grid_end = absolute
                .checked_add(frames as u64 - absolute % frames as u64)
                .ok_or(ProcessError::FrameOverflow)?;
            self.control_quantum = ControlQuantum {
                frames,
                valid: absolute..grid_end,
                tempo_bpm: block.context.tempo_bpm,
            };
        }
        let remaining_in_quantum = usize::try_from(self.control_quantum.valid.end - absolute)
            .map_err(|_| ProcessError::FrameOverflow)?;
        end = end.min(cursor + remaining_in_quantum);
        if let Some(remaining) = self
            .parameter_states
            .iter()
            .filter_map(ParameterSmoother::frames_until_bend)
            .min()
        {
            end = end.min(cursor + remaining);
        }
        for ((source, state), used) in self
            .compiled
            .sources
            .iter()
            .zip(&mut self.free_run_lfo_states)
            .zip(&self.compiled.used_voice_sources)
        {
            if let CompiledVoiceSource::Lfo(lfo) = &source.source
                && lfo.phase_mode == LfoPhaseMode::FreeRun
            {
                let knot = state.frames_until_knot(
                    lfo,
                    *used,
                    absolute,
                    spec.sample_rate,
                    block.context.tempo_bpm,
                    end - cursor,
                )?;
                end = end.min(cursor + knot);
            }
        }
        if let Some(remaining) = self.transport_boundary_remaining(
            block.context,
            cursor,
            spec.sample_rate,
            block.frames - cursor,
        ) {
            end = end.min(cursor + remaining);
        }
        Ok(if end <= cursor { cursor + 1 } else { end })
    }

    pub(crate) fn apply_events_at(
        &mut self,
        events: &[crate::process::ProcessEvent],
        absolute_frame: u64,
        accept_note_ons: bool,
        accept_parameter_changes: bool,
    ) -> Result<(), ProcessError> {
        self.absolute_frame = absolute_frame;
        self.control_quantum = ControlQuantum::default();
        for event in events {
            if let Err(error) = self.apply_event(
                event.kind,
                absolute_frame,
                accept_note_ons,
                accept_parameter_changes,
            ) {
                self.spec = None;
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn active_quantum_frames(
        &self,
        tempo_bpm: f64,
        sample_rate: f64,
        has_external_input: bool,
    ) -> usize {
        let smoothing_active = self
            .parameter_states
            .iter()
            .any(ParameterSmoother::needs_sub_quantum)
            || self.pitch_bend.is_active()
            || self.mod_wheel.is_active()
            || self.aftertouch.is_active();
        let fast_envelope = self.voices.iter().chain(&self.drain_voices).any(|voice| {
            voice.has_fast_mod_envelope(&self.compiled, self.quantum_triggers.fast_envelope_frames)
        });
        let followed_input = self.quantum_triggers.routed_envelope_follower && has_external_input;
        if smoothing_active
            || fast_envelope
            || followed_input
            || self.has_fast_modulation_rate(tempo_bpm, sample_rate)
        {
            SUB_QUANTUM_FRAMES
        } else {
            QUANTUM_FRAMES
        }
    }

    /// Whether a used LFO, step, or sample-and-hold source changes faster than one quantum.
    fn has_fast_modulation_rate(&self, tempo_bpm: f64, sample_rate: f64) -> bool {
        self.compiled
            .sources
            .iter()
            .zip(&self.compiled.used_voice_sources)
            .filter(|(_, used)| **used)
            .any(|(source, _)| match &source.source {
                CompiledVoiceSource::Lfo(lfo) => {
                    rate_per_second(lfo.rate, lfo.rate_unit, tempo_bpm)
                        >= HIGH_RATE_LFO_THRESHOLD_HZ
                }
                CompiledVoiceSource::Step(CompiledStep {
                    rate, rate_unit, ..
                })
                | CompiledVoiceSource::SampleHold(CompiledSampleHold {
                    rate, rate_unit, ..
                }) => {
                    let rate = rate_per_second(*rate, *rate_unit, tempo_bpm);
                    #[allow(clippy::cast_precision_loss)]
                    {
                        rate > 0.0 && sample_rate / rate <= QUANTUM_FRAMES as f64
                    }
                }
                _ => false,
            })
    }

    pub(crate) fn render_voice_span(
        &mut self,
        context: ProcessContext,
        input: &[&[f32]],
        start: usize,
        end: usize,
        output: &mut [&mut [f32]],
    ) -> Result<(), ProcessError> {
        let frames = end - start;
        let external_channels = [
            input
                .first()
                .and_then(|channel| channel.get(start..end))
                .unwrap_or(&[]),
            input
                .get(1)
                .and_then(|channel| channel.get(start..end))
                .unwrap_or(&[]),
        ];
        let external = ExternalAudioBlock::new(&external_channels[..input.len().min(2)]);
        let result = (|| {
            let spec = self.spec.ok_or(ProcessError::NotPrepared)?;
            self.advance_shared(frames, context, start, spec.sample_rate, external)?;
            let RuntimeScratch {
                layer_mono,
                layer_left,
                layer_right,
                voice_left,
                voice_right,
                parameter_spans,
                instrument_source_spans,
            } = &mut self.scratch;
            let shared =
                SharedParameterSpan::new(&*parameter_spans, &*instrument_source_spans, frames);
            Self::render_range(
                &mut self.voices,
                &mut self.drain_voices,
                &self.compiled,
                layer_mono,
                layer_left,
                layer_right,
                voice_left,
                voice_right,
                output,
                start,
                end,
                context.absolute_frame + start as u64,
                self.control_quantum.frames,
                spec.sample_rate,
                context.tempo_bpm,
                &self.free_run_lfo_spans,
                shared,
                self.layer_stems.as_mut(),
            )?;
            self.absolute_frame = context
                .absolute_frame
                .checked_add(end as u64)
                .ok_or(ProcessError::FrameOverflow)?;
            Ok(())
        })();
        if result.is_err() {
            self.spec = None;
        }
        result
    }

    pub(crate) fn evaluate_global_targets_for_span(
        &mut self,
        frames: usize,
    ) -> Result<(), ProcessError> {
        let RuntimeScratch {
            parameter_spans,
            instrument_source_spans,
            ..
        } = &self.scratch;
        let shared = SharedParameterSpan::new(parameter_spans, instrument_source_spans, frames);
        let result =
            Self::evaluate_global_targets(&self.compiled, &mut self.global_targets, shared);
        if result.is_err() {
            self.spec = None;
        }
        result
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    /// Return frames remaining until the next transport phase boundary.
    #[must_use]
    pub fn transport_boundary_remaining(
        &self,
        context: ProcessContext,
        offset: usize,
        sample_rate: f64,
        remaining: usize,
    ) -> Option<usize> {
        if context.transport_state == TransportState::Stopped {
            return None;
        }
        if !self.compiled.instrument_sources.iter().any(|source| {
            matches!(
                &source.source,
                CompiledInstrumentSourceKind::BeatPhase | CompiledInstrumentSourceKind::BarPhase
            )
        }) {
            return None;
        }
        let beats_per_second = context.tempo_bpm / (60.0 * sample_rate);
        if !beats_per_second.is_finite() || beats_per_second <= 0.0 {
            return None;
        }
        let offset = offset as f64;
        let beat_position = context.beat_position + offset * beats_per_second;
        let bar_position = context.bar_position
            + offset * beats_per_second / context.time_signature.beats_per_bar();
        let beats_per_bar = context.time_signature.beats_per_bar();
        let mut boundary = remaining;
        for source in &*self.compiled.instrument_sources {
            let (position, units_per_frame) = match &source.source {
                CompiledInstrumentSourceKind::BeatPhase => (beat_position, beats_per_second),
                CompiledInstrumentSourceKind::BarPhase => {
                    (bar_position, beats_per_second / beats_per_bar)
                }
                CompiledInstrumentSourceKind::PitchBend
                | CompiledInstrumentSourceKind::ModWheel
                | CompiledInstrumentSourceKind::Aftertouch
                | CompiledInstrumentSourceKind::Macro { .. }
                | CompiledInstrumentSourceKind::EnvelopeFollower(_) => continue,
            };
            let next = position.floor() + 1.0;
            let frames = (next - position) / units_per_frame;
            if frames.is_finite() && frames >= 1.0 {
                boundary = boundary.min(ceil_boundary_frames(frames));
            }
        }
        Some(boundary.max(1).min(remaining))
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    #[allow(clippy::too_many_lines)]
    /// Advance shared instrument controls for a span of frames.
    ///
    /// # Errors
    ///
    /// Returns an error when parameter evaluation fails.
    pub fn advance_shared(
        &mut self,
        frames: usize,
        context: crate::process::ProcessContext,
        offset: usize,
        sample_rate: f64,
        external: ExternalAudioBlock<'_>,
    ) -> Result<(), ProcessError> {
        for (state, span) in self
            .parameter_states
            .iter_mut()
            .zip(&mut self.scratch.parameter_spans)
        {
            let (start, end) = state.span(frames);
            *span = ParameterSpanValue { start, end };
        }

        let (pitch_start, pitch_end) = self.pitch_bend.span(frames);
        let (wheel_start, wheel_end) = self.mod_wheel.span(frames);
        let (touch_start, touch_end) = self.aftertouch.span(frames);
        let pitch = ValueSpan::linear(pitch_start, pitch_end);
        let wheel = ValueSpan::linear(wheel_start, wheel_end);
        let touch = ValueSpan::linear(touch_start, touch_end);
        let start_frame = context.absolute_frame.saturating_add(offset as u64);
        let beat_delta = if context.transport_state == TransportState::Playing {
            (start_frame.saturating_sub(context.absolute_frame) as f64) * context.tempo_bpm
                / (60.0 * sample_rate)
        } else {
            0.0
        };
        let frame_delta = if context.transport_state == TransportState::Playing {
            frames as f64 * context.tempo_bpm / (60.0 * sample_rate)
        } else {
            0.0
        };
        let start_beats = context.beat_position + beat_delta;
        let end_beats = start_beats + frame_delta;
        let beats_per_bar = context.time_signature.beats_per_bar();
        let start_bar = context.bar_position + beat_delta / beats_per_bar;
        let end_bar = start_bar + frame_delta / beats_per_bar;
        for (state, span) in self
            .instrument_source_states
            .iter_mut()
            .zip(&mut self.scratch.instrument_source_spans)
        {
            if let Some(state) = state {
                let result = state.advance_span(external, frames);
                *span = ParameterSpanValue {
                    start: result.start,
                    end: result.end,
                };
            }
        }
        for (((source, used), state), span) in self
            .compiled
            .sources
            .iter()
            .zip(&self.compiled.used_voice_sources)
            .zip(&mut self.free_run_lfo_states)
            .zip(&mut self.free_run_lfo_spans)
        {
            *span = if let CompiledVoiceSource::Lfo(lfo) = &source.source
                && lfo.phase_mode == LfoPhaseMode::FreeRun
            {
                Some(state.advance(
                    lfo,
                    *used,
                    frames,
                    start_frame,
                    sample_rate,
                    context.tempo_bpm,
                )?)
            } else {
                None
            };
        }
        for (source, span) in self
            .compiled
            .instrument_sources
            .iter()
            .zip(&mut self.scratch.instrument_source_spans)
        {
            let value = match &source.source {
                CompiledInstrumentSourceKind::PitchBend => pitch,
                CompiledInstrumentSourceKind::ModWheel => wheel,
                CompiledInstrumentSourceKind::Aftertouch => touch,
                CompiledInstrumentSourceKind::Macro { parameter } => {
                    let value = self
                        .scratch
                        .parameter_spans
                        .get(parameter.index())
                        .copied()
                        .ok_or_else(ProcessError::invalid_state)?;
                    ValueSpan::linear(value.start, value.end)
                }
                CompiledInstrumentSourceKind::BeatPhase => phase_span(start_beats, end_beats),
                CompiledInstrumentSourceKind::BarPhase => phase_span(start_bar, end_bar),
                CompiledInstrumentSourceKind::EnvelopeFollower(_) => {
                    ValueSpan::linear(span.start, span.end)
                }
            };
            *span = ParameterSpanValue {
                start: value.start,
                end: value.end,
            };
        }
        Ok(())
    }

    pub(crate) fn evaluate_global_targets(
        compiled: &CompiledInstrument,
        targets: &mut [ProcessorTargetSpan],
        shared: SharedParameterSpan<'_>,
    ) -> Result<(), ProcessError> {
        if targets.len() != compiled.global_processors.len() {
            return Err(ProcessError::invalid_state());
        }
        for (target, processor) in targets.iter_mut().zip(&compiled.global_processors) {
            *target = Self::evaluate_global_processor_target(compiled, processor, shared)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn evaluate_global_processor_target(
        compiled: &CompiledInstrument,
        processor: &CompiledProcessor,
        shared: SharedParameterSpan<'_>,
    ) -> Result<ProcessorTargetSpan, ProcessError> {
        match &processor.processor {
            CompiledProcessorKind::Filter(value) => Ok(ProcessorTargetSpan::Filter {
                cutoff: Self::evaluate_global_target(compiled, value.parameters.cutoff, shared)?,
                resonance: Self::evaluate_global_target(
                    compiled,
                    value.parameters.resonance,
                    shared,
                )?,
            }),
            CompiledProcessorKind::LadderFilter(value) => Ok(ProcessorTargetSpan::LadderFilter {
                cutoff: Self::evaluate_global_target(compiled, value.parameters.cutoff, shared)?,
                resonance: Self::evaluate_global_target(
                    compiled,
                    value.parameters.resonance,
                    shared,
                )?,
                drive: Self::evaluate_global_target(compiled, value.parameters.drive, shared)?,
            }),
            CompiledProcessorKind::Drive(value) => Ok(ProcessorTargetSpan::Drive {
                amount: Self::evaluate_global_target(compiled, value.amount, shared)?,
                mix: Self::evaluate_global_target(compiled, value.mix, shared)?,
            }),
            CompiledProcessorKind::Eq(value) => Ok(ProcessorTargetSpan::Eq {
                low_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.low_gain_db,
                    shared,
                )?,
                mid_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.mid_gain_db,
                    shared,
                )?,
                high_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.high_gain_db,
                    shared,
                )?,
                low_q: Self::evaluate_global_target(compiled, value.parameters.low_q, shared)?,
                high_q: Self::evaluate_global_target(compiled, value.parameters.high_q, shared)?,
            }),
            CompiledProcessorKind::Formant(value) => Ok(ProcessorTargetSpan::Formant {
                vowel_position: Self::evaluate_global_target(
                    compiled,
                    value.parameters.vowel_position,
                    shared,
                )?,
                formant_shift: Self::evaluate_global_target(
                    compiled,
                    value.parameters.formant_shift,
                    shared,
                )?,
                throat: Self::evaluate_global_target(compiled, value.parameters.throat, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Resonator(value) => Ok(ProcessorTargetSpan::Resonator {
                frequency_hz: Self::evaluate_global_target(
                    compiled,
                    value.parameters.frequency_hz,
                    shared,
                )?,
                decay_seconds: Self::evaluate_global_target(
                    compiled,
                    value.parameters.decay_seconds,
                    shared,
                )?,
                damping: Self::evaluate_global_target(compiled, value.parameters.damping, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Chorus(value) => Ok(ProcessorTargetSpan::Chorus {
                rate_hz: Self::evaluate_global_target(compiled, value.parameters.rate_hz, shared)?,
                depth: Self::evaluate_global_target(compiled, value.parameters.depth, shared)?,
                feedback: Self::evaluate_global_target(
                    compiled,
                    value.parameters.feedback,
                    shared,
                )?,
                width: Self::evaluate_global_target(compiled, value.parameters.width, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Flanger(value) => Ok(ProcessorTargetSpan::Flanger {
                rate_hz: Self::evaluate_global_target(compiled, value.parameters.rate_hz, shared)?,
                depth: Self::evaluate_global_target(compiled, value.parameters.depth, shared)?,
                feedback: Self::evaluate_global_target(
                    compiled,
                    value.parameters.feedback,
                    shared,
                )?,
                width: Self::evaluate_global_target(compiled, value.parameters.width, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Phaser(value) => Ok(ProcessorTargetSpan::Phaser {
                rate_hz: Self::evaluate_global_target(compiled, value.parameters.rate_hz, shared)?,
                depth: Self::evaluate_global_target(compiled, value.parameters.depth, shared)?,
                feedback: Self::evaluate_global_target(
                    compiled,
                    value.parameters.feedback,
                    shared,
                )?,
                width: Self::evaluate_global_target(compiled, value.parameters.width, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Delay(value) => Ok(ProcessorTargetSpan::Delay {
                feedback: Self::evaluate_global_target(compiled, value.feedback, shared)?,
                mix: Self::evaluate_global_target(compiled, value.mix, shared)?,
            }),
            CompiledProcessorKind::FrequencyShifter(value) => {
                Ok(ProcessorTargetSpan::FrequencyShifter {
                    shift_hz: Self::evaluate_global_target(
                        compiled,
                        value.parameters.shift_hz,
                        shared,
                    )?,
                    mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
                })
            }
            CompiledProcessorKind::Reverb(value) => Ok(ProcessorTargetSpan::Reverb {
                decay: Self::evaluate_global_target(compiled, value.decay, shared)?,
                damping: Self::evaluate_global_target(compiled, value.damping, shared)?,
                width: Self::evaluate_global_target(compiled, value.width, shared)?,
                mix: Self::evaluate_global_target(compiled, value.mix, shared)?,
            }),
            CompiledProcessorKind::Convolution(value) => Ok(ProcessorTargetSpan::Convolution {
                gain_db: Self::evaluate_global_target(compiled, value.parameters.gain_db, shared)?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Gate(value) => Ok(ProcessorTargetSpan::Gate {
                threshold_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.threshold_db,
                    shared,
                )?,
                range_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.range_db,
                    shared,
                )?,
            }),
            CompiledProcessorKind::TransientShaper(value) => {
                Ok(ProcessorTargetSpan::TransientShaper {
                    attack: Self::evaluate_global_target(
                        compiled,
                        value.parameters.attack,
                        shared,
                    )?,
                    sustain: Self::evaluate_global_target(
                        compiled,
                        value.parameters.sustain,
                        shared,
                    )?,
                    mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
                })
            }
            CompiledProcessorKind::Compressor(value) => Ok(ProcessorTargetSpan::Compressor {
                threshold_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.threshold_db,
                    shared,
                )?,
                ratio: Self::evaluate_global_target(compiled, value.parameters.ratio, shared)?,
                makeup_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.makeup_gain_db,
                    shared,
                )?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Vocoder(value) => Ok(ProcessorTargetSpan::Vocoder {
                modulator_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.modulator_gain_db,
                    shared,
                )?,
                output_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.output_gain_db,
                    shared,
                )?,
                mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::EnvelopeTransfer(value) => {
                Ok(ProcessorTargetSpan::EnvelopeTransfer {
                    input_gain_db: Self::evaluate_global_target(
                        compiled,
                        value.parameters.input_gain_db,
                        shared,
                    )?,
                    floor_db: Self::evaluate_global_target(
                        compiled,
                        value.parameters.floor_db,
                        shared,
                    )?,
                    mix: Self::evaluate_global_target(compiled, value.parameters.mix, shared)?,
                })
            }
            CompiledProcessorKind::SpectralMorph(value) => Ok(ProcessorTargetSpan::SpectralMorph {
                morph: Self::evaluate_global_target(compiled, value.parameters.morph, shared)?,
                output_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.output_gain_db,
                    shared,
                )?,
            }),
            CompiledProcessorKind::Limiter(value) => Ok(ProcessorTargetSpan::Limiter {
                ceiling_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.ceiling_db,
                    shared,
                )?,
                input_gain_db: Self::evaluate_global_target(
                    compiled,
                    value.parameters.input_gain_db,
                    shared,
                )?,
            }),
            CompiledProcessorKind::Bitcrusher(_) => Err(ProcessError::invalid_state()),
        }
    }

    pub(crate) fn evaluate_global_target(
        compiled: &CompiledInstrument,
        handle: sonalloy_schema::parameter::ParameterHandle,
        shared: SharedParameterSpan<'_>,
    ) -> Result<ValueSpan, ProcessError> {
        let descriptor = compiled.parameter_descriptor(handle).ok_or(
            ProcessError::ParameterHandleOutOfRange {
                handle: handle.index(),
            },
        )?;
        let base = shared
            .parameter(handle)
            .ok_or_else(ProcessError::invalid_state)?;
        let mut start_domain_sum = 0.0;
        let mut end_domain_sum = 0.0;
        let routes = compiled
            .routes_for_checked(handle)
            .ok_or_else(ProcessError::invalid_state)?;
        for route in routes {
            let source = match route.source {
                crate::ir::CompiledSourceRef::Instrument(handle) => shared
                    .instrument_source(handle)
                    .ok_or_else(ProcessError::invalid_state)?,
                crate::ir::CompiledSourceRef::Voice(_) => {
                    return Err(ProcessError::invalid_state());
                }
            };
            let control = match route.depth_control {
                Some(handle) => shared
                    .instrument_source(handle)
                    .ok_or_else(ProcessError::invalid_state)?,
                None => ValueSpan::linear(1.0, 1.0),
            };
            start_domain_sum +=
                route_domain_delta(source.start, route.depth, route.curve) * control.start;
            end_domain_sum +=
                route_domain_delta(source.end, route.depth, route.curve) * control.end;
        }
        let effective_maximum = compiled
            .effective_parameter_maximum(handle)
            .ok_or_else(ProcessError::invalid_state)?;
        evaluate_parameter_span(
            descriptor,
            base,
            start_domain_sum,
            end_domain_sum,
            effective_maximum,
        )
    }
}

impl RuntimeGeneration {
    pub(crate) fn reset_for_prepare(&mut self) {
        self.spec = None;
        self.voices.clear();
        self.drain_voices.clear();
        self.scratch.layer_mono.clear();
        self.scratch.layer_left.clear();
        self.scratch.layer_right.clear();
        self.scratch.voice_left.clear();
        self.scratch.voice_right.clear();
        self.scratch.parameter_spans.clear();
        self.scratch.instrument_source_spans.clear();
        self.note_layer_selection.clear();
        self.parameter_states.clear();
        self.pitch_bend.reset(0.0);
        self.mod_wheel.reset(0.0);
        self.aftertouch.reset(0.0);
        self.free_run_lfo_states.clear();
        self.free_run_lfo_spans.clear();
        self.sustain_down = false;
        self.held_notes.clear();
        if self.held_notes.capacity() < MAX_MONOPHONIC_HELD_NOTES {
            self.held_notes
                .reserve(MAX_MONOPHONIC_HELD_NOTES - self.held_notes.capacity());
        }
        self.global_processors = None;
        self.global_targets.clear();
        self.round_robin_counters.clear();
        self.absolute_frame = 0;
        self.control_quantum = ControlQuantum::default();
        self.instrument_source_states.clear();
        self.layer_stems = None;
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn prepare_inner(&mut self, spec: ProcessSpec) -> Result<(), ProcessError> {
        self.reset_for_prepare();

        spec.validate()?;
        if spec
            .sample_rate
            .total_cmp(&self.compiled.process_sample_rate)
            != std::cmp::Ordering::Equal
        {
            return Err(ProcessError::SampleRateMismatch {
                compiled: self.compiled.process_sample_rate,
                requested: spec.sample_rate,
            });
        }
        let required_input_channels = self.compiled.required_input_channels();
        if spec.input_channels != required_input_channels {
            return Err(ProcessError::InputChannelRequirementMismatch {
                compiled: required_input_channels,
                requested: spec.input_channels,
            });
        }
        self.scratch.layer_mono.resize(spec.max_block_size, 0.0);
        self.scratch.layer_left.resize(spec.max_block_size, 0.0);
        self.scratch.layer_right.resize(spec.max_block_size, 0.0);
        self.scratch.voice_left.resize(spec.max_block_size, 0.0);
        self.scratch.voice_right.resize(spec.max_block_size, 0.0);
        self.scratch.parameter_spans.resize(
            self.compiled.parameters().len(),
            ParameterSpanValue {
                start: 0.0,
                end: 0.0,
            },
        );
        self.scratch.instrument_source_spans.resize(
            self.compiled.instrument_sources.len(),
            ParameterSpanValue {
                start: 0.0,
                end: 0.0,
            },
        );
        self.note_layer_selection
            .resize(self.compiled.layers.len(), PreparedLayerSelection::Inactive);
        self.parameter_states = self
            .compiled
            .parameters()
            .iter()
            .map(|descriptor| {
                descriptor
                    .normalize(descriptor.default)
                    .map(ParameterSmoother::new)
                    .map_err(|_| ProcessError::InvalidCompiledParameterDefault)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.instrument_source_states = self
            .compiled
            .instrument_sources
            .iter()
            .map(|source| match &source.source {
                CompiledInstrumentSourceKind::EnvelopeFollower(compiled) => {
                    Some(EnvelopeFollowerRuntime::new(*compiled))
                }
                _ => None,
            })
            .collect();
        self.round_robin_counters = self
            .compiled
            .layers
            .iter()
            .map(|layer| match &layer.generator {
                CompiledGenerator::Sample(sample) => vec![0; sample.groups.len()],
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
                | CompiledGenerator::OperatorModulation(_) => Vec::new(),
            })
            .collect();
        let mut voices = Vec::with_capacity(self.compiled.performance.voice_count);
        for slot in 0..self.compiled.performance.voice_count {
            voices.push(VoiceRuntime::new(&self.compiled, spec, slot)?);
        }
        let drain_capacity = match self.compiled.performance.mode {
            crate::ir::CompiledPerformanceMode::Polyphonic { .. } => self
                .compiled
                .performance
                .voice_count
                .min(super::voice::MAX_DRAIN_VOICES),
            crate::ir::CompiledPerformanceMode::Monophonic { .. } => 1,
        };
        let mut drain_voices = Vec::with_capacity(drain_capacity);
        for slot in 0..drain_capacity {
            drain_voices.push(VoiceRuntime::new(
                &self.compiled,
                spec,
                self.compiled.performance.voice_count + slot,
            )?);
        }
        self.free_run_lfo_states = self
            .compiled
            .sources
            .iter()
            .map(|source| FreeRunLfoState::new(initial_free_run_phase(&source.source)))
            .collect();
        self.quantum_triggers = QuantumTriggers::new(&self.compiled, spec.sample_rate);
        self.free_run_lfo_spans = vec![None; self.compiled.sources.len()];
        let global_processors = StereoProcessorChain::new(&self.compiled.global_processors, spec)?;
        self.voices = voices;
        self.drain_voices = drain_voices;
        self.global_targets = self
            .compiled
            .global_processors
            .iter()
            .map(|processor| ProcessorTargetSpan::zero_for(&processor.processor))
            .collect();
        self.global_processors = Some(global_processors);
        self.spec = Some(spec);
        Ok(())
    }
}

impl RuntimeGeneration {
    #[allow(clippy::too_many_lines)]
    pub(crate) fn process_inner(
        &mut self,
        block: &mut ProcessBlock<'_>,
    ) -> Result<(), ProcessError> {
        self.process_inner_with_routing(block, true, true, true)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn process_inner_with_routing(
        &mut self,
        block: &mut ProcessBlock<'_>,
        accept_note_ons: bool,
        accept_parameter_changes: bool,
        apply_global: bool,
    ) -> Result<(), ProcessError> {
        clear_output(&mut *block.output, block.frames);
        self.validate_process_block(block, accept_parameter_changes)?;
        let next_frame = self
            .absolute_frame
            .checked_add(block.frames as u64)
            .ok_or(ProcessError::FrameOverflow)?;
        if block.frames == 0 {
            self.absolute_frame = next_frame;
            return Ok(());
        }

        let mut cursor = 0;
        let mut event_index = 0;
        while cursor < block.frames {
            let event_start = event_index;
            while event_index < block.events.len()
                && block.events[event_index].sample_offset == cursor
            {
                event_index += 1;
            }
            if event_start != event_index
                && let Err(error) = self.apply_events_at(
                    &block.events[event_start..event_index],
                    block.context.absolute_frame + cursor as u64,
                    accept_note_ons,
                    accept_parameter_changes,
                )
            {
                clear_output(&mut *block.output, block.frames);
                return Err(error);
            }
            let end = match self.next_span_end(block, cursor, event_index) {
                Ok(end) => end,
                Err(error) => {
                    self.spec = None;
                    clear_output(&mut *block.output, block.frames);
                    return Err(error);
                }
            };
            if let Err(error) =
                self.render_voice_span(block.context, block.input, cursor, end, block.output)
            {
                clear_output(&mut *block.output, block.frames);
                return Err(error);
            }
            let frames = end - cursor;
            if let Err(error) = self.evaluate_global_targets_for_span(frames) {
                clear_output(&mut *block.output, block.frames);
                return Err(error);
            }
            let external_channels = [
                block
                    .input
                    .first()
                    .and_then(|channel| channel.get(cursor..end))
                    .unwrap_or(&[]),
                block
                    .input
                    .get(1)
                    .and_then(|channel| channel.get(cursor..end))
                    .unwrap_or(&[]),
            ];
            let external = ExternalAudioBlock::new(
                &external_channels[..block.input.len().min(external_channels.len())],
            );
            let global_result = {
                if block.output.len() < 2 {
                    Err(ProcessError::invalid_state())
                } else {
                    let (left_channels, right_channels) = block.output.split_at_mut(1);
                    let left = left_channels
                        .first_mut()
                        .and_then(|channel| channel.get_mut(cursor..end));
                    let right = right_channels
                        .first_mut()
                        .and_then(|channel| channel.get_mut(cursor..end));
                    match (left, right) {
                        (Some(left), Some(right)) if apply_global => self
                            .global_processors
                            .as_mut()
                            .ok_or(ProcessError::NotPrepared)
                            .and_then(|processors| {
                                processors.process(
                                    &self.global_targets,
                                    block.context.tempo_bpm,
                                    external,
                                    left,
                                    right,
                                )
                            }),
                        (Some(_), Some(_)) => Ok(()),
                        _ => Err(ProcessError::invalid_state()),
                    }
                }
            };
            if let Err(error) = global_result {
                clear_output(&mut *block.output, block.frames);
                self.spec = None;
                return Err(error);
            }
            cursor = end;
        }
        self.absolute_frame = next_frame;
        Ok(())
    }
}

impl InstrumentProcessor for RuntimeGeneration {
    fn prepare(&mut self, spec: ProcessSpec) -> Result<(), ProcessError> {
        self.prepare_inner(spec)
    }

    fn activate(&mut self) -> Result<(), ProcessError> {
        if self.spec.is_none() {
            return Err(ProcessError::NotPrepared);
        }
        Ok(())
    }

    fn process(&mut self, block: ProcessBlock<'_>) -> Result<(), ProcessError> {
        let mut block = block;
        self.process_inner(&mut block)
    }

    fn reset(&mut self) -> Result<(), ProcessError> {
        if self.spec.is_none() {
            return Err(ProcessError::NotPrepared);
        }
        for voice in self.voices.iter_mut().chain(&mut self.drain_voices) {
            if let Err(error) = voice.reset(&self.compiled) {
                self.spec = None;
                return Err(error);
            }
        }
        if let Some(processors) = self.global_processors.as_mut() {
            processors.reset();
        }
        for (state, descriptor) in self
            .parameter_states
            .iter_mut()
            .zip(self.compiled.parameters())
        {
            let normalized = descriptor
                .normalize(descriptor.default)
                .map_err(|_| ProcessError::InvalidCompiledParameterDefault)
                .inspect_err(|_| {
                    self.spec = None;
                })?;
            state.reset(normalized);
        }
        for state in self.instrument_source_states.iter_mut().flatten() {
            state.reset();
        }
        self.pitch_bend.reset(0.0);
        self.mod_wheel.reset(0.0);
        self.aftertouch.reset(0.0);
        for (state, source) in self
            .free_run_lfo_states
            .iter_mut()
            .zip(&self.compiled.sources)
        {
            state.reset(initial_free_run_phase(&source.source));
        }
        self.free_run_lfo_spans.fill(None);
        self.sustain_down = false;
        self.held_notes.clear();
        self.scratch.layer_mono.fill(0.0);
        self.scratch.layer_left.fill(0.0);
        self.scratch.layer_right.fill(0.0);
        self.scratch.voice_left.fill(0.0);
        self.scratch.voice_right.fill(0.0);
        self.scratch.parameter_spans.fill(ParameterSpanValue {
            start: 0.0,
            end: 0.0,
        });
        self.scratch
            .instrument_source_spans
            .fill(ParameterSpanValue {
                start: 0.0,
                end: 0.0,
            });
        for target in &mut self.global_targets {
            target.clear();
        }
        for counters in &mut self.round_robin_counters {
            counters.fill(0);
        }
        self.absolute_frame = 0;
        self.control_quantum = ControlQuantum::default();
        Ok(())
    }

    fn deactivate(&mut self) -> Result<(), ProcessError> {
        if self.spec.is_none() {
            return Err(ProcessError::NotPrepared);
        }
        Ok(())
    }
}

fn initial_free_run_phase(source: &CompiledVoiceSource) -> f64 {
    match source {
        CompiledVoiceSource::Lfo(lfo) => f64::from(lfo.phase),
        _ => 0.0,
    }
}

/// Compile-time facts that force sub-quantum rendering while they apply.
#[derive(Debug, Clone, Copy, Default)]
struct QuantumTriggers {
    routed_envelope_follower: bool,
    fast_envelope_frames: usize,
}

impl QuantumTriggers {
    fn new(compiled: &CompiledInstrument, sample_rate: f64) -> Self {
        let routed_envelope_follower =
            compiled
                .instrument_sources
                .iter()
                .enumerate()
                .any(|(index, source)| {
                    matches!(
                        source.source,
                        CompiledInstrumentSourceKind::EnvelopeFollower(_)
                    ) && compiled.routes.iter().any(|route| {
                        matches!(
                            route.source,
                            crate::ir::CompiledSourceRef::Instrument(handle)
                                if handle.index() == index
                        )
                    })
                });
        Self {
            routed_envelope_follower,
            fast_envelope_frames: rounded_frame_count(sample_rate * FAST_MOD_ENV_THRESHOLD_SECONDS)
                .max(1),
        }
    }
}
