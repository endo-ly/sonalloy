use crate::dsp::{cosine_fade_gain, db_to_linear};
use crate::ir::{
    CompiledAnalogDrift, CompiledGenerator, CompiledInstrument, CompiledLayer, CompiledProcessor,
    CompiledProcessorKind, CompiledSourceRef, GeneratorOutputMode, SourceHandle, cents_to_ratio,
    midi_note_frequency,
};
use crate::process::{NoteId, ProcessError, ProcessSpec};
use sonalloy_schema::definition::FILTER_CUTOFF_HZ_MIN;

use super::adsr::AdsrRuntime;
use super::external_audio::ExternalAudioBlock;
use super::generator::GeneratorRuntime;
use super::instrument::QUANTUM_FRAMES;
use super::mix::{MonoPanStepper, StereoPanStepper};
use super::modulation::{
    LayerGeneratorTargetSpan, LayerTargetSpan, SharedParameterSpan, ValueSpan, VoiceTargetScratch,
    evaluate_parameter_span, route_domain_delta,
};
use super::processor::{LayerProcessorChain, ProcessorTargetSpan, StereoProcessorChain};
use super::smoothing::{Smoother, frames_to_grid, rounded_frame_count};
use super::source::{SegmentedVoiceSource, SourceTiming};
use super::stem::LayerStemCapture;
use crate::dsp::{bipolar_f32, splitmix64_finalizer};

const ESTIMATED_LEVEL_TAU_SECONDS: f64 = 0.030;
/// Initial phase offset that decorrelates the filter drift from the pitch drift.
const FILTER_DRIFT_PHASE_OFFSET: f64 = 0.37;

/// Runtime state of one polyphonic voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    /// No note is assigned.
    Idle,
    /// A note is held or its envelope is sustaining.
    Active,
    /// Note Off has started the release envelopes.
    Releasing,
    /// The sounding note is fading out before the voice is freed.
    FadingOut,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NoteRequest {
    pub(crate) note_id: NoteId,
    pub(crate) note_number: u8,
    pub(crate) velocity: u8,
    pub(crate) started_at_frame: u64,
}

/// Maximum number of voices that can fade out in parallel after a steal.
pub(crate) const MAX_DRAIN_VOICES: usize = 16;

const MONOPHONIC_PORTAMENTO_DEFAULT_FRAMES: usize = 0;

#[derive(Debug, Clone, Copy)]
struct DriftSpan {
    pitch_cents: ValueSpan,
    filter_cents: ValueSpan,
}

/// Deterministic per-voice pitch and filter drift.
#[derive(Debug, Clone, Copy)]
struct AnalogDriftRuntime {
    compiled: Option<CompiledAnalogDrift>,
    voice_slot: usize,
    phase_pitch: f64,
    step_pitch: u64,
    phase_filter: f64,
    step_filter: u64,
    segment_remaining: usize,
    pitch_value: f32,
    filter_value: f32,
}

impl AnalogDriftRuntime {
    fn new(compiled: Option<CompiledAnalogDrift>, voice_slot: usize) -> Self {
        Self {
            compiled,
            voice_slot,
            phase_pitch: 0.0,
            step_pitch: 0,
            phase_filter: FILTER_DRIFT_PHASE_OFFSET,
            step_filter: 0,
            segment_remaining: 0,
            pitch_value: 0.0,
            filter_value: 0.0,
        }
    }

    fn reset(&mut self) {
        *self = Self::new(self.compiled, self.voice_slot);
    }

    fn advance(
        &mut self,
        frames: usize,
        sample_rate: f64,
        note_id: NoteId,
        absolute_frame: u64,
    ) -> DriftSpan {
        let Some(compiled) = self.compiled else {
            return DriftSpan {
                pitch_cents: ValueSpan::linear(0.0, 0.0),
                filter_cents: ValueSpan::linear(0.0, 0.0),
            };
        };
        if frames == 0 {
            return DriftSpan {
                pitch_cents: ValueSpan::linear(0.0, 0.0),
                filter_cents: ValueSpan::linear(0.0, 0.0),
            };
        }
        if self.segment_remaining == 0 {
            self.segment_remaining = frames_to_grid(absolute_frame, QUANTUM_FRAMES);
            self.pitch_value = drift_value(
                compiled.seed,
                self.voice_slot,
                note_id,
                0,
                self.step_pitch,
                self.phase_pitch,
            );
            self.filter_value = drift_value(
                compiled.seed,
                self.voice_slot,
                note_id,
                1,
                self.step_filter,
                self.phase_filter,
            );
        }
        debug_assert!(frames <= self.segment_remaining);
        let chunk = frames;
        advance_drift_phase(
            &mut self.phase_pitch,
            &mut self.step_pitch,
            compiled,
            chunk,
            sample_rate,
        );
        advance_drift_phase(
            &mut self.phase_filter,
            &mut self.step_filter,
            compiled,
            chunk,
            sample_rate,
        );
        self.segment_remaining -= chunk;
        DriftSpan {
            pitch_cents: ValueSpan::linear(
                self.pitch_value * compiled.pitch_cents,
                self.pitch_value * compiled.pitch_cents,
            ),
            filter_cents: ValueSpan::linear(
                self.filter_value * compiled.filter_cents,
                self.filter_value * compiled.filter_cents,
            ),
        }
    }
}

fn advance_drift_phase(
    phase: &mut f64,
    step: &mut u64,
    compiled: CompiledAnalogDrift,
    frames: usize,
    sample_rate: f64,
) {
    #[allow(clippy::cast_precision_loss)]
    let advance = frames as f64 * f64::from(compiled.rate_hz) / sample_rate;
    *phase += advance;
    let whole = phase.floor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        *step = step.saturating_add(whole as u64);
    }
    *phase -= whole;
}

fn drift_value(
    seed: u64,
    voice_slot: usize,
    note_id: NoteId,
    channel: u64,
    step: u64,
    phase: f64,
) -> f32 {
    let first = drift_node(seed, voice_slot, note_id, channel, step);
    let second = drift_node(seed, voice_slot, note_id, channel, step.saturating_add(1));
    let weight = (1.0 - (std::f64::consts::PI * phase).cos()) / 2.0;
    #[allow(clippy::cast_possible_truncation)]
    {
        (f64::from(first) + (f64::from(second) - f64::from(first)) * weight) as f32
    }
}

fn drift_node(seed: u64, voice_slot: usize, note_id: NoteId, channel: u64, step: u64) -> f32 {
    bipolar_f32(splitmix64_finalizer(
        seed ^ (voice_slot as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ note_id.wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ channel.wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ step,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedLayerSelection {
    Inactive,
    Armed { sample_zone: Option<usize> },
    Active { sample_zone: Option<usize> },
}

impl NoteRequest {
    pub(crate) fn new(
        note_id: NoteId,
        note_number: u8,
        velocity: u8,
        started_at_frame: u64,
    ) -> Self {
        Self {
            note_id,
            note_number,
            velocity,
            started_at_frame,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CosineFade {
    start: f32,
    elapsed: usize,
    total: usize,
    active: bool,
}

impl CosineFade {
    fn new(value: f32) -> Self {
        Self {
            start: value,
            elapsed: 0,
            total: 0,
            active: false,
        }
    }

    fn reset(&mut self, value: f32) {
        *self = Self::new(value);
    }

    fn start(&mut self, frames: usize) {
        self.start = self.current_gain();
        self.elapsed = 0;
        self.total = frames;
        self.active = true;
        if frames == 0 {
            self.active = false;
        }
    }

    fn frames_until_target(&self) -> Option<usize> {
        self.active.then(|| self.total - self.elapsed)
    }

    fn current_gain(&self) -> f32 {
        if !self.active {
            return self.start;
        }
        #[allow(clippy::cast_precision_loss)]
        let remaining = (self.total - self.elapsed) as f64;
        self.start * cosine_fade_gain(remaining, self.total)
    }

    fn next_gain(&mut self) -> f32 {
        let gain = self.current_gain();
        if self.active {
            self.elapsed += 1;
            if self.elapsed >= self.total {
                self.active = false;
                self.start = 0.0;
            }
        }
        gain
    }
}

struct LayerRuntime {
    envelope: AdsrRuntime,
    generator: GeneratorRuntime,
    output_mode: GeneratorOutputMode,
    processors: LayerProcessorChain,
    active: bool,
    armed: bool,
    armed_sample_zone: Option<usize>,
    instrument_latency_frames: usize,
    delay: LayerDelayCompensation,
    choke_gain: CosineFade,
    choking: bool,
}

struct LayerDelayCompensation {
    delay_frames: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    position: usize,
    pending_frames: usize,
}

impl LayerDelayCompensation {
    fn new(delay_frames: usize) -> Self {
        Self {
            delay_frames,
            left: vec![0.0; delay_frames],
            right: vec![0.0; delay_frames],
            position: 0,
            pending_frames: 0,
        }
    }

    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.position = 0;
        self.pending_frames = 0;
    }

    fn has_pending(&self) -> bool {
        self.pending_frames > 0
    }

    fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.delay_frames == 0 {
            return (left, right);
        }
        let output = (self.left[self.position], self.right[self.position]);
        self.left[self.position] = left;
        self.right[self.position] = right;
        self.position += 1;
        if self.position == self.delay_frames {
            self.position = 0;
        }
        self.pending_frames = self.pending_frames.saturating_add(1).min(self.delay_frames);
        output
    }

    fn process_silence(&mut self) -> (f32, f32) {
        if self.delay_frames == 0 || self.pending_frames == 0 {
            return (0.0, 0.0);
        }
        let output = (self.left[self.position], self.right[self.position]);
        self.left[self.position] = 0.0;
        self.right[self.position] = 0.0;
        self.position += 1;
        if self.position == self.delay_frames {
            self.position = 0;
        }
        self.pending_frames -= 1;
        output
    }

    fn set_delay_frames(&mut self, delay_frames: usize) {
        debug_assert!(delay_frames <= self.left.len());
        self.delay_frames = delay_frames;
        self.position = 0;
        self.pending_frames = 0;
    }
}

impl LayerRuntime {
    fn new(
        compiled: &CompiledLayer,
        spec: ProcessSpec,
        instrument_latency_frames: usize,
    ) -> Result<Self, ProcessError> {
        let generator = GeneratorRuntime::new(&compiled.generator, spec)?;
        let output_mode = compiled.generator.output_mode();
        let processors = LayerProcessorChain::new(&compiled.processors, spec, output_mode)?;
        Ok(Self {
            envelope: AdsrRuntime::new(compiled.envelope),
            output_mode,
            generator,
            processors,
            active: false,
            armed: false,
            armed_sample_zone: None,
            instrument_latency_frames,
            delay: LayerDelayCompensation::new(instrument_latency_frames),
            choke_gain: CosineFade::new(1.0),
            choking: false,
        })
    }

    fn start(
        &mut self,
        note: NoteRequest,
        sample_zone: Option<usize>,
        compiled: &CompiledLayer,
    ) -> Result<(), ProcessError> {
        self.generator.start(
            note.note_id,
            compiled.definition_index,
            f32::from(note.velocity) / 127.0,
            sample_zone,
            &compiled.generator,
        )?;
        self.delay.reset();
        self.delay.set_delay_frames(
            self.instrument_latency_frames
                .saturating_sub(self.generator.active_intrinsic_latency_frames()),
        );
        self.armed = false;
        self.armed_sample_zone = None;
        self.envelope.note_on();
        self.choke_gain.reset(1.0);
        self.choking = false;
        self.active = true;
        Ok(())
    }

    fn arm(&mut self, sample_zone: Option<usize>) {
        self.active = false;
        self.armed = true;
        self.armed_sample_zone = sample_zone;
    }

    fn start_armed(
        &mut self,
        note: NoteRequest,
        compiled: &CompiledLayer,
    ) -> Result<(), ProcessError> {
        let sample_zone = self.armed_sample_zone.take();
        self.start(note, sample_zone, compiled)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_source(
        &mut self,
        frames: usize,
        note_number: u8,
        pitch_offset_start: f32,
        pitch_offset_end: f32,
        sample_rate: f64,
        tempo_bpm: f64,
        targets: &LayerGeneratorTargetSpan,
        mono: &mut [f32],
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<bool, ProcessError> {
        self.generator.render(
            frames,
            note_number,
            pitch_offset_start,
            pitch_offset_end,
            sample_rate,
            tempo_bpm,
            targets,
            mono,
            left,
            right,
        )
    }

    /// Combine every pitch deviation, in cents, that the generator applies to its note.
    fn pitch_offset_cents(&self, tuning: f32, drift: f32, glide: f32) -> f32 {
        if self.generator.follows_glide() {
            tuning + drift + glide
        } else {
            tuning + drift
        }
    }

    fn retrigger(
        &mut self,
        note: NoteRequest,
        sample_zone: Option<usize>,
        compiled: &CompiledLayer,
    ) -> Result<(), ProcessError> {
        self.generator.start(
            note.note_id,
            compiled.definition_index,
            f32::from(note.velocity) / 127.0,
            sample_zone,
            &compiled.generator,
        )?;
        self.envelope.retrigger();
        self.choke_gain.reset(1.0);
        self.choking = false;
        self.active = true;
        self.armed = false;
        self.armed_sample_zone = None;
        Ok(())
    }

    fn note_off(&mut self) {
        self.generator.note_off();
        self.envelope.note_off();
    }

    fn reset(&mut self) -> Result<(), ProcessError> {
        self.generator.reset()?;
        self.processors.reset();
        self.delay.reset();
        self.envelope.reset();
        self.active = false;
        self.armed = false;
        self.armed_sample_zone = None;
        self.choke_gain.reset(1.0);
        self.choking = false;
        Ok(())
    }

    fn reset_state(&mut self) {
        self.processors.reset();
        self.delay.reset();
        self.envelope.reset();
        self.active = false;
        self.armed = false;
        self.armed_sample_zone = None;
        self.choke_gain.reset(1.0);
        self.choking = false;
    }
}

/// One prepared voice and its owned DSP and source state.
pub struct VoiceRuntime {
    state: VoiceState,
    note_id: Option<NoteId>,
    note_number: u8,
    velocity: u8,
    started_at_frame: u64,
    key_down: bool,
    sustain_held: bool,
    estimated_level: f32,
    estimated_level_alpha: f32,
    steal_fade_frames: usize,
    sample_rate: f64,
    layers: Vec<LayerRuntime>,
    processors: StereoProcessorChain,
    source_states: Vec<SegmentedVoiceSource>,
    source_spans: Vec<ValueSpan>,
    targets: VoiceTargetScratch,
    fade_out_total: usize,
    fade_out_remaining: usize,
    voice_processor_tail_frames: usize,
    voice_processor_tail_remaining: usize,
    pitch_glide: Smoother,
    pitch_glide_span: ValueSpan,
    analog_drift: AnalogDriftRuntime,
    pitch_drift: ValueSpan,
    filter_drift_ratio: ValueSpan,
}

impl VoiceRuntime {
    /// Prepare one voice runtime for a compiled instrument and process spec.
    ///
    /// # Errors
    ///
    /// Returns an error when the process spec or compiled configuration is invalid.
    pub(crate) fn new(
        compiled: &CompiledInstrument,
        spec: ProcessSpec,
        voice_slot: usize,
    ) -> Result<Self, ProcessError> {
        let layers = compiled
            .layers
            .iter()
            .map(|layer| LayerRuntime::new(layer, spec, compiled.layer_alignment_latency_frames))
            .collect::<Result<Vec<_>, _>>()?;
        let processors = StereoProcessorChain::new(&compiled.voice_processors, spec)?;
        let source_states = compiled
            .sources
            .iter()
            .map(|source| SegmentedVoiceSource::new(&source.source))
            .collect::<Vec<_>>();
        let source_spans = vec![ValueSpan::linear(0.0, 0.0); compiled.sources.len()];
        Ok(Self {
            state: VoiceState::Idle,
            note_id: None,
            note_number: 0,
            velocity: 0,
            started_at_frame: 0,
            key_down: false,
            sustain_held: false,
            estimated_level: 0.0,
            #[allow(clippy::cast_possible_truncation)]
            estimated_level_alpha: (-1.0 / (spec.sample_rate * ESTIMATED_LEVEL_TAU_SECONDS)).exp()
                as f32,
            steal_fade_frames: rounded_frame_count(
                spec.sample_rate * super::instrument::STEAL_FADE_OUT_SECONDS,
            )
            .max(1),
            sample_rate: spec.sample_rate,
            layers,
            processors,
            source_states,
            source_spans,
            targets: VoiceTargetScratch::new(&compiled.layers, &compiled.voice_processors),
            fade_out_total: 0,
            fade_out_remaining: 0,
            voice_processor_tail_frames: voice_processor_tail_frames(&compiled.voice_processors),
            voice_processor_tail_remaining: 0,
            pitch_glide: Smoother::new(0.0),
            pitch_glide_span: ValueSpan::linear(0.0, 0.0),
            analog_drift: AnalogDriftRuntime::new(compiled.analog_drift, voice_slot),
            pitch_drift: ValueSpan::linear(0.0, 0.0),
            filter_drift_ratio: ValueSpan::linear(1.0, 1.0),
        })
    }

    /// Return the voice lifecycle state.
    #[must_use]
    pub fn state(&self) -> VoiceState {
        self.state
    }

    pub(crate) fn choke_group(
        &mut self,
        compiled: &CompiledInstrument,
        group: usize,
        frames: usize,
    ) {
        for (layer, definition) in self.layers.iter_mut().zip(&compiled.layers) {
            if definition.choke_group != Some(group) {
                continue;
            }
            if (layer.active || layer.delay.has_pending()) && !layer.choking {
                layer.choking = true;
                layer.choke_gain.start(frames);
            }
        }
    }

    /// Return the frame at which the current note started.
    #[must_use]
    pub(crate) fn started_at_frame(&self) -> u64 {
        self.started_at_frame
    }

    pub(crate) fn estimated_level(&self) -> f32 {
        self.estimated_level
    }

    /// Return the traced note identity and state when the voice is sounding.
    #[must_use]
    pub fn trace_identity(&self) -> Option<(NoteId, u8, u8, VoiceState)> {
        self.note_id
            .map(|note_id| (note_id, self.note_number, self.velocity, self.state))
    }

    /// Return whether the voice owns a note identity.
    #[must_use]
    pub fn contains_note_id(&self, note_id: NoteId) -> bool {
        self.note_id == Some(note_id)
    }

    /// Return the note frequency including Portamento.
    pub(crate) fn pitch_hz(&self) -> f32 {
        midi_note_frequency(self.note_number, cents_to_ratio(self.pitch_glide.current()))
    }

    /// Return the frequency requested from a layer's generator for the given Layer Tuning.
    ///
    /// The result is `None` while the layer is silent or plays a zone with a fixed pitch.
    pub(crate) fn layer_pitch_hz(&self, index: usize, tuning_cents: f32) -> Option<f32> {
        let layer = self.layers.get(index)?;
        (layer.active && layer.generator.follows_glide()).then(|| {
            let offset = layer.pitch_offset_cents(
                tuning_cents,
                self.pitch_drift.end,
                self.pitch_glide.current(),
            );
            midi_note_frequency(self.note_number, cents_to_ratio(offset))
        })
    }

    /// Return the current portamento offset in cents.
    #[must_use]
    pub fn portamento_offset_cents(&self) -> f32 {
        self.pitch_glide.current()
    }

    pub(crate) fn has_fast_mod_envelope(
        &self,
        compiled: &CompiledInstrument,
        threshold_frames: usize,
    ) -> bool {
        if self.state == VoiceState::Idle {
            return false;
        }
        compiled
            .sources
            .iter()
            .zip(&self.source_states)
            .zip(&compiled.used_voice_sources)
            .any(|((source, state), used)| {
                *used
                    && state
                        .current_segment_samples(&source.source)
                        .is_some_and(|samples| samples <= threshold_frames)
            })
    }

    /// Return whether a layer is active on the voice.
    #[must_use]
    pub fn trace_layer_active(&self, index: usize) -> bool {
        self.layers.get(index).is_some_and(|layer| layer.active)
    }

    pub(crate) fn trace_source_value(
        &self,
        compiled: &CompiledInstrument,
        handle: SourceHandle,
    ) -> Option<f32> {
        let definition = &compiled.sources.get(handle.index())?.source;
        self.source_states
            .get(handle.index())?
            .current_value(definition)
    }

    /// Fade out the sounding note and cancel it when its key is choked.
    pub(crate) fn choke(&mut self, is_choked: impl Fn(u8) -> bool, fade_frames: usize) -> bool {
        if matches!(self.state, VoiceState::Active | VoiceState::Releasing)
            && is_choked(self.note_number)
        {
            self.start_drain_fade(fade_frames);
            return true;
        }
        false
    }

    pub(crate) fn fade_out_remaining(&self) -> usize {
        self.fade_out_remaining
    }

    /// Start the raised-cosine fade used by choke and voice-stealing paths.
    pub(crate) fn start_drain_fade(&mut self, fade_frames: usize) {
        self.state = VoiceState::FadingOut;
        self.fade_out_total = fade_frames;
        self.fade_out_remaining = fade_frames;
    }

    pub(crate) fn transition_legato(
        &mut self,
        compiled: &CompiledInstrument,
        request: NoteRequest,
        portamento_frames: Option<usize>,
    ) -> Result<(), ProcessError> {
        if self.state != VoiceState::Active || self.note_id.is_none() {
            return Err(ProcessError::invalid_state());
        }
        let current_pitch = f32::from(self.note_number) * 100.0 + self.pitch_glide.current();
        let target_offset = current_pitch - f32::from(request.note_number) * 100.0;
        self.note_id = Some(request.note_id);
        self.note_number = request.note_number;
        self.velocity = request.velocity;
        self.started_at_frame = request.started_at_frame;
        self.key_down = true;
        self.sustain_held = false;
        self.pitch_glide.reset(target_offset);
        self.pitch_glide.set_target(
            0.0,
            portamento_frames.unwrap_or(MONOPHONIC_PORTAMENTO_DEFAULT_FRAMES),
        );
        for (source, state) in compiled.sources.iter().zip(&mut self.source_states) {
            state.transition_note(
                &source.source,
                request.note_id,
                request.note_number,
                request.velocity,
                self.sample_rate,
            )?;
        }
        Ok(())
    }

    pub(crate) fn retrigger_monophonic(
        &mut self,
        compiled: &CompiledInstrument,
        request: NoteRequest,
        layer_selection: &[PreparedLayerSelection],
        portamento_frames: Option<usize>,
    ) -> Result<(), ProcessError> {
        if layer_selection.len() != self.layers.len() {
            return Err(ProcessError::invalid_state());
        }
        let current_pitch = if self.note_id.is_some() {
            f32::from(self.note_number) * 100.0 + self.pitch_glide.current()
        } else {
            f32::from(request.note_number) * 100.0
        };
        let steal_fade_frames = self.steal_fade_frames;
        for ((layer, selection), compiled_layer) in self
            .layers
            .iter_mut()
            .zip(layer_selection)
            .zip(&compiled.layers)
        {
            match selection {
                PreparedLayerSelection::Active { sample_zone } => {
                    if layer.active {
                        layer.retrigger(request, *sample_zone, compiled_layer)?;
                    } else {
                        layer.start(request, *sample_zone, compiled_layer)?;
                    }
                }
                PreparedLayerSelection::Armed { sample_zone } => layer.arm(*sample_zone),
                PreparedLayerSelection::Inactive => {
                    layer.armed = false;
                    layer.armed_sample_zone = None;
                    if layer.active && !layer.choking {
                        layer.choking = true;
                        layer.choke_gain.start(steal_fade_frames);
                    }
                }
            }
        }
        self.note_id = Some(request.note_id);
        self.note_number = request.note_number;
        self.velocity = request.velocity;
        self.started_at_frame = request.started_at_frame;
        self.key_down = true;
        self.sustain_held = false;
        self.state = VoiceState::Active;
        for (source, state) in compiled.sources.iter().zip(&mut self.source_states) {
            state.retrigger(&source.source, request.note_id)?;
            state.transition_note(
                &source.source,
                request.note_id,
                request.note_number,
                request.velocity,
                self.sample_rate,
            )?;
        }
        let target_offset = current_pitch - f32::from(request.note_number) * 100.0;
        self.pitch_glide.reset(target_offset);
        self.pitch_glide.set_target(
            0.0,
            portamento_frames.unwrap_or(MONOPHONIC_PORTAMENTO_DEFAULT_FRAMES),
        );
        if !self.has_active_layer() {
            self.reset_to_idle(compiled);
        }
        Ok(())
    }

    pub(crate) fn release_note(
        &mut self,
        compiled: &CompiledInstrument,
        note_id: NoteId,
        sustain_down: bool,
    ) -> Result<(), ProcessError> {
        if self.note_id != Some(note_id) {
            return Ok(());
        }
        if matches!(self.state, VoiceState::Active) {
            if sustain_down {
                self.key_down = false;
                self.sustain_held = true;
                return Ok(());
            }
            self.begin_release(compiled)?;
        }
        Ok(())
    }

    pub(crate) fn release_sustain(
        &mut self,
        compiled: &CompiledInstrument,
    ) -> Result<(), ProcessError> {
        if self.state == VoiceState::Active && !self.key_down && self.sustain_held {
            self.begin_release(compiled)?;
        }
        Ok(())
    }

    fn begin_release(&mut self, compiled: &CompiledInstrument) -> Result<(), ProcessError> {
        if !matches!(self.state, VoiceState::Active) {
            return Ok(());
        }
        let note_id = self.note_id.ok_or_else(ProcessError::invalid_state)?;
        let note = NoteRequest::new(
            note_id,
            self.note_number,
            self.velocity,
            self.started_at_frame,
        );
        for (index, layer) in self.layers.iter_mut().enumerate() {
            let compiled_layer = compiled
                .layers
                .get(index)
                .ok_or_else(ProcessError::invalid_state)?;
            if layer.active {
                let ignore_note_off = matches!(
                    &compiled_layer.generator,
                    CompiledGenerator::Sample(sample)
                        if sample.note_off_behavior
                            == sonalloy_schema::definition::SampleNoteOffBehavior::Ignore
                );
                if !ignore_note_off {
                    layer.note_off();
                }
            } else if layer.armed {
                layer.start_armed(note, compiled_layer)?;
            }
        }
        for (source, state) in compiled.sources.iter().zip(&mut self.source_states) {
            state.note_off(&source.source)?;
        }
        self.key_down = false;
        self.sustain_held = false;
        self.state = VoiceState::Releasing;
        Ok(())
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) fn render_span(
        &mut self,
        frames: usize,
        absolute_frame: u64,
        quantum_frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
        compiled: &CompiledInstrument,
        shared: SharedParameterSpan<'_>,
        free_run_lfo_spans: &[Option<ValueSpan>],
        layer_mono: &mut [f32],
        layer_left: &mut [f32],
        layer_right: &mut [f32],
        voice_left: &mut [f32],
        voice_right: &mut [f32],
        mut layer_stems: Option<&mut LayerStemCapture>,
    ) -> Result<(), ProcessError> {
        if frames == 0 {
            return Ok(());
        }
        if self.layers.len() != compiled.layers.len()
            || self.targets.layers.len() != compiled.layers.len()
            || self.targets.layer_processors.len() != compiled.layers.len()
            || self.targets.voice_processors.len() != compiled.voice_processors.len()
            || self.source_states.len() != compiled.sources.len()
            || self.source_spans.len() != compiled.sources.len()
            || free_run_lfo_spans.len() != compiled.sources.len()
            || layer_mono.len() < frames
            || layer_left.len() < frames
            || layer_right.len() < frames
            || voice_left.len() < frames
            || voice_right.len() < frames
            || self
                .targets
                .layer_processors
                .iter()
                .zip(&compiled.layers)
                .any(|(targets, layer)| targets.len() != layer.processors.len())
        {
            return Err(ProcessError::invalid_state());
        }
        voice_left[..frames].fill(0.0);
        voice_right[..frames].fill(0.0);
        if self.state == VoiceState::Idle {
            return Ok(());
        }
        let note_id = self.note_id.unwrap_or_default();
        let timing = SourceTiming {
            sample_rate,
            tempo_bpm,
            note_id,
        };
        for (source, state) in compiled.sources.iter().zip(&mut self.source_states) {
            state.follow_tempo(&source.source, tempo_bpm)?;
        }
        let mut offset = 0;
        while offset < frames {
            if self.state == VoiceState::Idle {
                break;
            }
            let mut chunk =
                self.next_voice_boundary(compiled, free_run_lfo_spans, frames - offset, timing);
            if !self.has_active_layer() && self.voice_processor_tail_remaining > 0 {
                chunk = chunk.min(self.voice_processor_tail_remaining);
            }
            if self.state == VoiceState::FadingOut {
                chunk = chunk.min(self.fade_out_remaining);
            }
            if chunk == 0 {
                if self.state == VoiceState::FadingOut {
                    self.reset_to_idle(compiled);
                    continue;
                }
                chunk = 1.min(frames - offset);
            }
            let drift = self.analog_drift.advance(
                chunk,
                sample_rate,
                note_id,
                absolute_frame + offset as u64,
            );
            self.pitch_drift = drift.pitch_cents;
            self.filter_drift_ratio = ValueSpan::geometric(
                cents_to_ratio(drift.filter_cents.start),
                cents_to_ratio(drift.filter_cents.end),
            );
            let subspan = shared.subspan(offset, chunk);
            self.advance_source_spans(
                compiled,
                offset,
                chunk,
                frames,
                frames_to_grid(absolute_frame + offset as u64, quantum_frames),
                timing,
                free_run_lfo_spans,
            )?;
            let (pitch_start, pitch_end) = self.pitch_glide.span(chunk);
            self.pitch_glide_span = ValueSpan::linear(pitch_start, pitch_end);
            self.evaluate_targets(compiled, subspan)?;
            self.render_active_segment(
                chunk,
                sample_rate,
                tempo_bpm,
                &mut layer_mono[offset..offset + chunk],
                &mut layer_left[offset..offset + chunk],
                &mut layer_right[offset..offset + chunk],
                &mut voice_left[offset..offset + chunk],
                &mut voice_right[offset..offset + chunk],
                absolute_frame + offset as u64,
                layer_stems.as_deref_mut(),
            )?;
            if self.state == VoiceState::FadingOut {
                let fade_out = Some((self.fade_out_remaining, self.fade_out_total));
                for frame in 0..chunk {
                    let gain = fade_out_gain(fade_out, frame);
                    voice_left[offset + frame] *= gain;
                    voice_right[offset + frame] *= gain;
                }
                self.fade_out_remaining = self.fade_out_remaining.saturating_sub(chunk);
            }
            for index in offset..offset + chunk {
                let sample_peak = voice_left[index].abs().max(voice_right[index].abs());
                self.estimated_level = update_estimated_level(
                    self.estimated_level,
                    self.estimated_level_alpha,
                    sample_peak,
                );
            }
            offset += chunk;
            if (!self.has_active_layer() && self.voice_processor_tail_remaining == 0)
                || (self.state == VoiceState::FadingOut && self.fade_out_remaining == 0)
            {
                self.reset_to_idle(compiled);
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self, compiled: &CompiledInstrument) -> Result<(), ProcessError> {
        for layer in &mut self.layers {
            layer.reset()?;
        }
        self.processors.reset();
        self.analog_drift.reset();
        self.clear_assignment_state(compiled);
        Ok(())
    }

    fn has_active_layer(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.active || layer.armed || layer.delay.has_pending())
    }

    pub(crate) fn carry_over_free_run_phases(
        &mut self,
        previous: &Self,
    ) -> Result<(), ProcessError> {
        for (layer, previous_layer) in self.layers.iter_mut().zip(&previous.layers) {
            layer
                .generator
                .carry_over_free_run_phases(&previous_layer.generator)?;
        }
        Ok(())
    }

    pub(crate) fn start_note(
        &mut self,
        compiled: &CompiledInstrument,
        request: NoteRequest,
        layer_selection: &[PreparedLayerSelection],
    ) -> Result<(), ProcessError> {
        self.reset_note_state(compiled);
        self.activate_note(compiled, request, layer_selection, true, false)
    }

    fn activate_note(
        &mut self,
        compiled: &CompiledInstrument,
        note: NoteRequest,
        layer_selection: &[PreparedLayerSelection],
        key_down: bool,
        sustain_held: bool,
    ) -> Result<(), ProcessError> {
        if layer_selection.len() != self.layers.len() {
            return Err(ProcessError::invalid_state());
        }
        self.note_id = Some(note.note_id);
        self.note_number = note.note_number;
        self.velocity = note.velocity;
        self.started_at_frame = note.started_at_frame;
        self.key_down = key_down;
        self.sustain_held = sustain_held;
        for (index, (layer, selection)) in self.layers.iter_mut().zip(layer_selection).enumerate() {
            let compiled_layer = compiled
                .layers
                .get(index)
                .ok_or_else(ProcessError::invalid_state)?;
            match selection {
                PreparedLayerSelection::Armed { sample_zone } => layer.arm(*sample_zone),
                PreparedLayerSelection::Active { sample_zone } => {
                    layer.start(note, *sample_zone, compiled_layer)?;
                }
                PreparedLayerSelection::Inactive => {}
            }
        }
        self.initialize_source_state(compiled, note);
        if !self.has_active_layer() {
            self.reset_to_idle(compiled);
            return Ok(());
        }
        self.state = VoiceState::Active;
        self.estimated_level = 0.0;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn render_active_segment(
        &mut self,
        frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
        layer_mono: &mut [f32],
        layer_left: &mut [f32],
        layer_right: &mut [f32],
        voice_left: &mut [f32],
        voice_right: &mut [f32],
        absolute_frame: u64,
        mut layer_stems: Option<&mut LayerStemCapture>,
    ) -> Result<(), ProcessError> {
        voice_left[..frames].fill(0.0);
        voice_right[..frames].fill(0.0);
        let has_active_layer = self.has_active_layer();
        let fade_out = (self.state == VoiceState::FadingOut)
            .then_some((self.fade_out_remaining, self.fade_out_total));
        let targets = &self.targets;
        for (index, layer) in self.layers.iter_mut().enumerate() {
            if !layer.active && !layer.delay.has_pending() {
                continue;
            }
            let was_active = layer.active;
            let target = targets.layers[index];
            let generator_finished = if was_active {
                match layer.output_mode {
                    GeneratorOutputMode::Mono => layer_mono[..frames].fill(0.0),
                    GeneratorOutputMode::Stereo => {
                        layer_left[..frames].fill(0.0);
                        layer_right[..frames].fill(0.0);
                    }
                }
                let finished = layer.render_source(
                    frames,
                    self.note_number,
                    layer.pitch_offset_cents(
                        target.tuning.start,
                        self.pitch_drift.start,
                        self.pitch_glide_span.start,
                    ),
                    layer.pitch_offset_cents(
                        target.tuning.end,
                        self.pitch_drift.end,
                        self.pitch_glide_span.end,
                    ),
                    sample_rate,
                    tempo_bpm,
                    &target.generator,
                    layer_mono,
                    layer_left,
                    layer_right,
                )?;
                match layer.output_mode {
                    GeneratorOutputMode::Mono => layer.processors.process_mono(
                        &targets.layer_processors[index],
                        &mut layer_mono[..frames],
                    )?,
                    GeneratorOutputMode::Stereo => layer.processors.process_stereo(
                        &targets.layer_processors[index],
                        &mut layer_left[..frames],
                        &mut layer_right[..frames],
                    )?,
                }
                finished
            } else {
                true
            };
            let mut gain = linear_gain_span(target.gain, target.gain_weight).stepper(frames);
            let mut mono_pan = MonoPanStepper::new(target.pan, frames);
            let mut stereo_pan = StereoPanStepper::new(target.pan, frames);
            let mut stem = match layer_stems.as_deref_mut() {
                Some(stems) => Some(
                    stems
                        .span(index, absolute_frame, frames)
                        .ok_or_else(ProcessError::invalid_state)?,
                ),
                None => None,
            };
            for frame in 0..frames {
                let (input_left, input_right) = if was_active {
                    let envelope = layer.envelope.next_sample();
                    let amplitude = envelope * gain.next_value();
                    match layer.output_mode {
                        GeneratorOutputMode::Mono => {
                            let mono = layer_mono[frame] * amplitude;
                            let (left_gain, right_gain) = mono_pan.next_gains();
                            (mono * left_gain, mono * right_gain)
                        }
                        GeneratorOutputMode::Stereo => stereo_pan.next_matrix().apply(
                            layer_left[frame] * amplitude,
                            layer_right[frame] * amplitude,
                        ),
                    }
                } else {
                    (0.0, 0.0)
                };
                let (output_left, output_right) = if was_active {
                    layer.delay.process(input_left, input_right)
                } else {
                    layer.delay.process_silence()
                };
                let choke_gain = layer.choke_gain.next_gain();
                voice_left[frame] += output_left * choke_gain;
                voice_right[frame] += output_right * choke_gain;
                if let Some([stem_left, stem_right]) = &mut stem {
                    let gain = choke_gain * fade_out_gain(fade_out, frame);
                    stem_left[frame] += output_left * gain;
                    stem_right[frame] += output_right * gain;
                }
                if layer.choking && layer.choke_gain.frames_until_target().is_none() {
                    layer.active = false;
                    layer.delay.reset();
                }
            }
            if was_active && (layer.envelope.is_idle() || generator_finished) {
                layer.active = false;
            }
        }
        self.processors.process(
            &targets.voice_processors,
            tempo_bpm,
            ExternalAudioBlock::new(&[]),
            &mut voice_left[..frames],
            &mut voice_right[..frames],
        )?;
        if has_active_layer {
            self.voice_processor_tail_remaining = self.voice_processor_tail_frames;
        } else {
            self.voice_processor_tail_remaining =
                self.voice_processor_tail_remaining.saturating_sub(frames);
        }
        Ok(())
    }

    pub(crate) fn reset_to_idle(&mut self, compiled: &CompiledInstrument) {
        for layer in &mut self.layers {
            layer.reset_state();
        }
        self.processors.reset();
        self.clear_assignment_state(compiled);
    }

    fn clear_assignment_state(&mut self, compiled: &CompiledInstrument) {
        self.state = VoiceState::Idle;
        self.note_id = None;
        self.note_number = 0;
        self.velocity = 0;
        self.key_down = false;
        self.sustain_held = false;
        self.estimated_level = 0.0;
        self.fade_out_total = 0;
        self.fade_out_remaining = 0;
        self.voice_processor_tail_remaining = 0;
        self.pitch_glide.reset(0.0);
        self.pitch_glide_span = ValueSpan::linear(0.0, 0.0);
        self.pitch_drift = ValueSpan::linear(0.0, 0.0);
        self.filter_drift_ratio = ValueSpan::linear(1.0, 1.0);
        self.analog_drift.reset();
        self.reset_source_state(compiled);
    }

    fn reset_note_state(&mut self, compiled: &CompiledInstrument) {
        for layer in &mut self.layers {
            layer.reset_state();
        }
        self.processors.reset();
        self.fade_out_total = 0;
        self.fade_out_remaining = 0;
        self.voice_processor_tail_remaining = 0;
        self.reset_source_state(compiled);
        self.pitch_glide.reset(0.0);
        self.pitch_glide_span = ValueSpan::linear(0.0, 0.0);
    }

    fn initialize_source_state(&mut self, compiled: &CompiledInstrument, note: NoteRequest) {
        for ((source, state), used) in compiled
            .sources
            .iter()
            .zip(&mut self.source_states)
            .zip(&compiled.used_voice_sources)
        {
            if !*used {
                continue;
            }
            state.note_on(
                &source.source,
                note.note_id,
                note.note_number,
                note.velocity,
            );
        }
    }

    fn reset_source_state(&mut self, compiled: &CompiledInstrument) {
        for (source, state) in compiled.sources.iter().zip(&mut self.source_states) {
            state.reset(&source.source);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_source_spans(
        &mut self,
        compiled: &CompiledInstrument,
        offset: usize,
        frames: usize,
        total_frames: usize,
        to_grid: usize,
        timing: SourceTiming,
        free_run_lfo_spans: &[Option<ValueSpan>],
    ) -> Result<(), ProcessError> {
        for (index, (((source, state), span), used)) in compiled
            .sources
            .iter()
            .zip(&mut self.source_states)
            .zip(&mut self.source_spans)
            .zip(&compiled.used_voice_sources)
            .enumerate()
        {
            if !*used {
                *span = ValueSpan::linear(0.0, 0.0);
                continue;
            }
            if let Some(shared) = free_run_lfo_spans[index] {
                *span = shared.subspan_linear(offset, frames, total_frames);
                continue;
            }
            *span = state.advance(&source.source, frames, to_grid, timing)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn evaluate_targets(
        &mut self,
        compiled: &CompiledInstrument,
        shared: SharedParameterSpan<'_>,
    ) -> Result<(), ProcessError> {
        for (index, layer) in compiled.layers.iter().enumerate() {
            if !self.layers[index].active {
                continue;
            }
            let pan = self.evaluate_target(compiled, layer.parameters.pan, shared)?;
            let generator = match &layer.generator {
                CompiledGenerator::Oscillator(value) => {
                    self.evaluate_oscillator_targets(compiled, value, shared)?
                }
                CompiledGenerator::Noise(value) => LayerGeneratorTargetSpan::Noise {
                    correlation: self.evaluate_target(compiled, value.correlation, shared)?,
                },
                CompiledGenerator::PhysicalString(value) => {
                    LayerGeneratorTargetSpan::PhysicalString {
                        decay_seconds: self.evaluate_target(
                            compiled,
                            value.parameters.decay_seconds,
                            shared,
                        )?,
                        brightness: self.evaluate_target(
                            compiled,
                            value.parameters.brightness,
                            shared,
                        )?,
                        stiffness: self.evaluate_target(
                            compiled,
                            value.parameters.stiffness,
                            shared,
                        )?,
                        coupling: self.evaluate_target(
                            compiled,
                            value.parameters.coupling,
                            shared,
                        )?,
                        body_resonance: self.evaluate_target(
                            compiled,
                            value.parameters.body_resonance,
                            shared,
                        )?,
                    }
                }
                CompiledGenerator::Modal(value) => LayerGeneratorTargetSpan::Modal {
                    structure: self.evaluate_target(
                        compiled,
                        value.parameters.structure,
                        shared,
                    )?,
                    brightness: self.evaluate_target(
                        compiled,
                        value.parameters.brightness,
                        shared,
                    )?,
                    decay: self.evaluate_target(compiled, value.parameters.decay, shared)?,
                    position: self.evaluate_target(compiled, value.parameters.position, shared)?,
                    stereo_width: self.evaluate_target(
                        compiled,
                        value.parameters.stereo_width,
                        shared,
                    )?,
                },
                CompiledGenerator::Additive(value) => LayerGeneratorTargetSpan::Additive {
                    morph: self.evaluate_target(compiled, value.parameters.morph, shared)?,
                    spectrum_tilt: self.evaluate_target(
                        compiled,
                        value.parameters.spectrum_tilt,
                        shared,
                    )?,
                    inharmonicity: self.evaluate_target(
                        compiled,
                        value.parameters.inharmonicity,
                        shared,
                    )?,
                },
                CompiledGenerator::Formant(value) => {
                    self.evaluate_formant_targets(compiled, value, shared)?
                }
                CompiledGenerator::Sample(_) => LayerGeneratorTargetSpan::Sample,
                CompiledGenerator::Granular(value) => LayerGeneratorTargetSpan::Granular {
                    position: self.evaluate_target(compiled, value.parameters.position, shared)?,
                    grain_size: self.evaluate_target(
                        compiled,
                        value.parameters.grain_size,
                        shared,
                    )?,
                    density: self.evaluate_target(compiled, value.parameters.density, shared)?,
                    pitch: self.evaluate_target(compiled, value.parameters.pitch, shared)?,
                    randomness: self.evaluate_target(
                        compiled,
                        value.parameters.randomness,
                        shared,
                    )?,
                    pan_spread: self.evaluate_target(
                        compiled,
                        value.parameters.pan_spread,
                        shared,
                    )?,
                },
                CompiledGenerator::WaveSequence(_) => LayerGeneratorTargetSpan::WaveSequence,
                CompiledGenerator::Wavetable(value) => {
                    self.evaluate_wavetable_targets(compiled, value, shared)?
                }
                CompiledGenerator::Spectral(value) => {
                    self.evaluate_spectral_targets(compiled, value, shared)?
                }
                CompiledGenerator::OperatorModulation(value) => {
                    LayerGeneratorTargetSpan::OperatorModulation {
                        operators: [
                            self.evaluate_operator_target(compiled, value, 0, shared)?,
                            self.evaluate_operator_target(compiled, value, 1, shared)?,
                            self.evaluate_operator_target(compiled, value, 2, shared)?,
                            self.evaluate_operator_target(compiled, value, 3, shared)?,
                        ],
                        unison_detune: value
                            .unison_detune
                            .map(|handle| self.evaluate_target(compiled, handle, shared))
                            .transpose()?,
                        unison_spread: value
                            .unison_spread
                            .map(|handle| self.evaluate_target(compiled, handle, shared))
                            .transpose()?,
                    }
                }
            };
            self.targets.layers[index] = LayerTargetSpan {
                gain: self.evaluate_target(compiled, layer.parameters.gain, shared)?,
                gain_weight: ValueSpan::linear(1.0, 1.0),
                pan,
                tuning: self.evaluate_target(compiled, layer.parameters.tuning, shared)?,
                generator,
            };
            for (processor_index, processor) in layer.processors.iter().enumerate() {
                let mut target = self.evaluate_processor_target(compiled, processor, shared)?;
                apply_filter_drift(&mut target, self.filter_drift_ratio, processor);
                self.targets.layer_processors[index][processor_index] = target;
            }
        }
        for (processor_index, processor) in compiled.voice_processors.iter().enumerate() {
            let mut target = self.evaluate_processor_target(compiled, processor, shared)?;
            apply_filter_drift(&mut target, self.filter_drift_ratio, processor);
            self.targets.voice_processors[processor_index] = target;
        }
        for vector in &compiled.vectors {
            match *vector {
                crate::ir::CompiledVector::TwoWay { position, layers } => {
                    let position = self.evaluate_target(compiled, position, shared)?;
                    let left = map_span(position, |value| {
                        (value * std::f32::consts::FRAC_PI_2).cos()
                    });
                    let right = map_span(position, |value| {
                        (value * std::f32::consts::FRAC_PI_2).sin()
                    });
                    self.targets.layers[layers[0]].gain_weight =
                        multiply_span(self.targets.layers[layers[0]].gain_weight, left);
                    self.targets.layers[layers[1]].gain_weight =
                        multiply_span(self.targets.layers[layers[1]].gain_weight, right);
                }
                crate::ir::CompiledVector::FourWay { x, y, layers } => {
                    let x = self.evaluate_target(compiled, x, shared)?;
                    let y = self.evaluate_target(compiled, y, shared)?;
                    let x_cos = map_span(x, |value| (value * std::f32::consts::FRAC_PI_2).cos());
                    let x_sin = map_span(x, |value| (value * std::f32::consts::FRAC_PI_2).sin());
                    let y_cos = map_span(y, |value| (value * std::f32::consts::FRAC_PI_2).cos());
                    let y_sin = map_span(y, |value| (value * std::f32::consts::FRAC_PI_2).sin());
                    let weights = [
                        multiply_span(x_cos, y_cos),
                        multiply_span(x_sin, y_cos),
                        multiply_span(x_cos, y_sin),
                        multiply_span(x_sin, y_sin),
                    ];
                    for (layer, weight) in layers.into_iter().zip(weights) {
                        self.targets.layers[layer].gain_weight =
                            multiply_span(self.targets.layers[layer].gain_weight, weight);
                    }
                }
            }
        }
        Ok(())
    }

    fn evaluate_spectral_targets(
        &self,
        compiled: &CompiledInstrument,
        value: &crate::ir::CompiledSpectral,
        shared: SharedParameterSpan<'_>,
    ) -> Result<LayerGeneratorTargetSpan, ProcessError> {
        Ok(LayerGeneratorTargetSpan::Spectral {
            position: self.evaluate_target(compiled, value.parameters.position, shared)?,
            freeze: self.evaluate_target(compiled, value.parameters.freeze, shared)?,
            blur: self.evaluate_target(compiled, value.parameters.blur, shared)?,
            shift: self.evaluate_target(compiled, value.parameters.shift, shared)?,
            morph: value
                .parameters
                .morph
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
        })
    }

    fn evaluate_wavetable_targets(
        &self,
        compiled: &CompiledInstrument,
        value: &crate::ir::CompiledWavetable,
        shared: SharedParameterSpan<'_>,
    ) -> Result<LayerGeneratorTargetSpan, ProcessError> {
        Ok(LayerGeneratorTargetSpan::Wavetable {
            position: self.evaluate_target(compiled, value.parameters.position, shared)?,
            unison_detune: value
                .parameters
                .unison_detune
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            unison_spread: value
                .parameters
                .unison_spread
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
        })
    }

    fn evaluate_oscillator_targets(
        &mut self,
        compiled: &CompiledInstrument,
        oscillator: &crate::ir::CompiledOscillator,
        shared: SharedParameterSpan<'_>,
    ) -> Result<LayerGeneratorTargetSpan, ProcessError> {
        let sync_ratio = match oscillator.backend {
            crate::ir::CompiledOscillatorBackend::Basic
            | crate::ir::CompiledOscillatorBackend::PhaseDomain => None,
            crate::ir::CompiledOscillatorBackend::VariableShapeSync { sync_ratio } => {
                Some(self.evaluate_target(compiled, sync_ratio, shared)?)
            }
        };
        Ok(LayerGeneratorTargetSpan::Oscillator {
            pulse_width: oscillator
                .parameters
                .pulse_width
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            sync_ratio,
            waveshape: oscillator
                .parameters
                .waveshape
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            phase_distortion: oscillator
                .parameters
                .phase_distortion
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            wavefold: oscillator
                .parameters
                .wavefold
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            oscillator_feedback: oscillator
                .parameters
                .oscillator_feedback
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            unison_detune: oscillator
                .parameters
                .unison_detune
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            unison_spread: oscillator
                .parameters
                .unison_spread
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
        })
    }

    fn evaluate_formant_targets(
        &mut self,
        compiled: &CompiledInstrument,
        formant: &crate::ir::CompiledFormant,
        shared: SharedParameterSpan<'_>,
    ) -> Result<LayerGeneratorTargetSpan, ProcessError> {
        Ok(LayerGeneratorTargetSpan::Formant {
            vowel_position: self.evaluate_target(
                compiled,
                formant.parameters.vowel_position,
                shared,
            )?,
            formant_shift: self.evaluate_target(
                compiled,
                formant.parameters.formant_shift,
                shared,
            )?,
            throat: self.evaluate_target(compiled, formant.parameters.throat, shared)?,
            spectral_tilt: self.evaluate_target(
                compiled,
                formant.parameters.spectral_tilt,
                shared,
            )?,
            aspiration: self.evaluate_target(compiled, formant.parameters.aspiration, shared)?,
        })
    }

    fn evaluate_operator_target(
        &self,
        compiled: &CompiledInstrument,
        operator_modulation: &crate::ir::CompiledOperatorModulation,
        index: usize,
        shared: SharedParameterSpan<'_>,
    ) -> Result<super::modulation::OperatorTargetSpan, ProcessError> {
        let parameters = operator_modulation
            .parameters
            .get(index)
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        Ok(super::modulation::OperatorTargetSpan {
            ratio: self.evaluate_target(compiled, parameters.ratio, shared)?,
            detune: self.evaluate_target(compiled, parameters.detune, shared)?,
            level: parameters
                .level
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            modulation_amount: parameters
                .modulation_amount
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
            feedback: parameters
                .feedback
                .map(|handle| self.evaluate_target(compiled, handle, shared))
                .transpose()?,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn evaluate_processor_target(
        &self,
        compiled: &CompiledInstrument,
        processor: &crate::ir::CompiledProcessor,
        shared: SharedParameterSpan<'_>,
    ) -> Result<ProcessorTargetSpan, ProcessError> {
        match &processor.processor {
            CompiledProcessorKind::Filter(value) => {
                let cutoff = self.evaluate_target(compiled, value.parameters.cutoff, shared)?;
                Ok(ProcessorTargetSpan::Filter {
                    cutoff,
                    resonance: self.evaluate_target(
                        compiled,
                        value.parameters.resonance,
                        shared,
                    )?,
                })
            }
            CompiledProcessorKind::LadderFilter(value) => Ok(ProcessorTargetSpan::LadderFilter {
                cutoff: self.evaluate_target(compiled, value.parameters.cutoff, shared)?,
                resonance: self.evaluate_target(compiled, value.parameters.resonance, shared)?,
                drive: self.evaluate_target(compiled, value.parameters.drive, shared)?,
            }),
            CompiledProcessorKind::Drive(value) => Ok(ProcessorTargetSpan::Drive {
                amount: self.evaluate_target(compiled, value.amount, shared)?,
                mix: self.evaluate_target(compiled, value.mix, shared)?,
            }),
            CompiledProcessorKind::Eq(value) => Ok(ProcessorTargetSpan::Eq {
                low_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.low_gain_db,
                    shared,
                )?,
                mid_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.mid_gain_db,
                    shared,
                )?,
                high_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.high_gain_db,
                    shared,
                )?,
                low_q: self.evaluate_target(compiled, value.parameters.low_q, shared)?,
                high_q: self.evaluate_target(compiled, value.parameters.high_q, shared)?,
            }),
            CompiledProcessorKind::Formant(value) => Ok(ProcessorTargetSpan::Formant {
                vowel_position: self.evaluate_target(
                    compiled,
                    value.parameters.vowel_position,
                    shared,
                )?,
                formant_shift: self.evaluate_target(
                    compiled,
                    value.parameters.formant_shift,
                    shared,
                )?,
                throat: self.evaluate_target(compiled, value.parameters.throat, shared)?,
                mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Resonator(value) => Ok(ProcessorTargetSpan::Resonator {
                frequency_hz: self.evaluate_target(
                    compiled,
                    value.parameters.frequency_hz,
                    shared,
                )?,
                decay_seconds: self.evaluate_target(
                    compiled,
                    value.parameters.decay_seconds,
                    shared,
                )?,
                damping: self.evaluate_target(compiled, value.parameters.damping, shared)?,
                mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Compressor(value) => Ok(ProcessorTargetSpan::Compressor {
                threshold_db: self.evaluate_target(
                    compiled,
                    value.parameters.threshold_db,
                    shared,
                )?,
                ratio: self.evaluate_target(compiled, value.parameters.ratio, shared)?,
                makeup_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.makeup_gain_db,
                    shared,
                )?,
                mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Vocoder(value) => Ok(ProcessorTargetSpan::Vocoder {
                modulator_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.modulator_gain_db,
                    shared,
                )?,
                output_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.output_gain_db,
                    shared,
                )?,
                mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::EnvelopeTransfer(value) => {
                Ok(ProcessorTargetSpan::EnvelopeTransfer {
                    input_gain_db: self.evaluate_target(
                        compiled,
                        value.parameters.input_gain_db,
                        shared,
                    )?,
                    floor_db: self.evaluate_target(compiled, value.parameters.floor_db, shared)?,
                    mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
                })
            }
            CompiledProcessorKind::SpectralMorph(value) => Ok(ProcessorTargetSpan::SpectralMorph {
                morph: self.evaluate_target(compiled, value.parameters.morph, shared)?,
                output_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.output_gain_db,
                    shared,
                )?,
            }),
            CompiledProcessorKind::Limiter(value) => Ok(ProcessorTargetSpan::Limiter {
                ceiling_db: self.evaluate_target(compiled, value.parameters.ceiling_db, shared)?,
                input_gain_db: self.evaluate_target(
                    compiled,
                    value.parameters.input_gain_db,
                    shared,
                )?,
            }),
            CompiledProcessorKind::Bitcrusher(value) => Ok(ProcessorTargetSpan::Bitcrusher {
                bit_depth: self.evaluate_target(compiled, value.parameters.bit_depth, shared)?,
                sample_rate_ratio: self.evaluate_target(
                    compiled,
                    value.parameters.sample_rate_ratio,
                    shared,
                )?,
                mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
            }),
            CompiledProcessorKind::Gate(value) => Ok(ProcessorTargetSpan::Gate {
                threshold_db: self.evaluate_target(
                    compiled,
                    value.parameters.threshold_db,
                    shared,
                )?,
                range_db: self.evaluate_target(compiled, value.parameters.range_db, shared)?,
            }),
            CompiledProcessorKind::TransientShaper(value) => {
                Ok(ProcessorTargetSpan::TransientShaper {
                    attack: self.evaluate_target(compiled, value.parameters.attack, shared)?,
                    sustain: self.evaluate_target(compiled, value.parameters.sustain, shared)?,
                    mix: self.evaluate_target(compiled, value.parameters.mix, shared)?,
                })
            }
            CompiledProcessorKind::Chorus(_)
            | CompiledProcessorKind::Flanger(_)
            | CompiledProcessorKind::Phaser(_)
            | CompiledProcessorKind::FrequencyShifter(_)
            | CompiledProcessorKind::Delay(_)
            | CompiledProcessorKind::Reverb(_)
            | CompiledProcessorKind::Convolution(_) => Err(ProcessError::invalid_state()),
        }
    }

    fn evaluate_target(
        &self,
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
                CompiledSourceRef::Voice(handle) => self
                    .source_spans
                    .get(handle.index())
                    .copied()
                    .ok_or_else(ProcessError::invalid_state)?,
                CompiledSourceRef::Instrument(handle) => shared
                    .instrument_source(handle)
                    .ok_or_else(ProcessError::invalid_state)?,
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

    fn next_voice_boundary(
        &self,
        compiled: &CompiledInstrument,
        free_run_lfo_spans: &[Option<ValueSpan>],
        remaining: usize,
        timing: SourceTiming,
    ) -> usize {
        let mut boundary = remaining;
        for layer in &self.layers {
            if let Some(frames) = layer.choke_gain.frames_until_target() {
                boundary = boundary.min(frames);
            }
            if !layer.active {
                continue;
            }
            if let Some(frames) = layer.envelope.frames_until_segment_end()
                && frames > 0
            {
                boundary = boundary.min(frames);
            }
        }
        if let Some(frames) = self.pitch_glide.frames_until_target() {
            boundary = boundary.min(frames);
        }
        for (((source, state), used), free_run) in compiled
            .sources
            .iter()
            .zip(&self.source_states)
            .zip(&compiled.used_voice_sources)
            .zip(free_run_lfo_spans)
        {
            if *used && free_run.is_none() {
                boundary = boundary.min(state.frames_until_knot(&source.source, timing, remaining));
            }
        }
        boundary.max(1).min(remaining)
    }
}

/// Return the gain `frame` frames into a span of a stolen voice's fade, given the frames that
/// remained at the span start and the fade length. A voice that is not fading keeps unity gain.
fn fade_out_gain(fade_out: Option<(usize, usize)>, frame: usize) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    fade_out.map_or(1.0, |(remaining, total)| {
        cosine_fade_gain(remaining.saturating_sub(frame) as f64, total)
    })
}

/// Frames still buffered inside the voice processor chain when every layer has finished.
fn voice_processor_tail_frames(processors: &[CompiledProcessor]) -> usize {
    processors
        .iter()
        .map(|processor| processor.processor.intrinsic_latency_frames())
        .sum()
}

fn update_estimated_level(current: f32, alpha: f32, sample_peak: f32) -> f32 {
    (current - sample_peak).mul_add(alpha, sample_peak)
}

/// Map both endpoints of a linear-domain span, used for pan and vector weight
/// geometry whose intermediate values follow the mapped endpoints.
fn map_span(span: ValueSpan, map: impl Fn(f32) -> f32) -> ValueSpan {
    ValueSpan::linear(map(span.start), map(span.end))
}

/// Multiply two linear-domain spans, used for gain and weight mixing.
fn multiply_span(left: ValueSpan, right: ValueSpan) -> ValueSpan {
    ValueSpan::linear(left.start * right.start, left.end * right.end)
}

/// Convert a gain span in decibels into a geometric linear gain span and scale
/// it by a weight span.
fn linear_gain_span(gain_db: ValueSpan, weight: ValueSpan) -> ValueSpan {
    let start = db_to_linear(gain_db.start) * weight.start;
    let end = db_to_linear(gain_db.end) * weight.end;
    if start > 0.0 && end > 0.0 {
        ValueSpan::geometric(start, end)
    } else {
        ValueSpan::linear(start, end)
    }
}

fn apply_filter_drift(
    target: &mut ProcessorTargetSpan,
    ratio: ValueSpan,
    processor: &CompiledProcessor,
) {
    let maximum = match &processor.processor {
        CompiledProcessorKind::Filter(value) => value.effective_max_cutoff_hz,
        CompiledProcessorKind::LadderFilter(value) => value.effective_max_cutoff_hz,
        _ => return,
    };
    let (ProcessorTargetSpan::Filter { cutoff, .. }
    | ProcessorTargetSpan::LadderFilter { cutoff, .. }) = target
    else {
        return;
    };
    *cutoff = ValueSpan::geometric(
        (cutoff.start * ratio.start).clamp(FILTER_CUTOFF_HZ_MIN, maximum),
        (cutoff.end * ratio.end).clamp(FILTER_CUTOFF_HZ_MIN, maximum),
    );
}

#[cfg(test)]
mod tests {
    use super::{
        CosineFade, LayerDelayCompensation, ValueSpan, linear_gain_span,
        voice_processor_tail_frames,
    };
    use crate::ir::{
        CompiledFlangerProcessor, CompiledGateParameters, CompiledGateProcessor,
        CompiledModulationDelayParameters, CompiledProcessor, CompiledProcessorKind,
    };
    use crate::modulation::curve_value;
    use sonalloy_schema::parameter::ParameterHandle;

    #[test]
    fn voice_tail_sums_every_intrinsic_processor_latency() {
        let flanger = CompiledProcessor {
            id: "flange".to_owned(),
            processor: CompiledProcessorKind::Flanger(CompiledFlangerProcessor {
                delay_frames: 96.0,
                max_delay_frames: 480,
                sample_rate: 48_000.0,
                through_zero: true,
                dry_delay_frames: 96,
                latency_frames: 96,
                parameters: CompiledModulationDelayParameters {
                    rate_hz: ParameterHandle::new(0),
                    depth: ParameterHandle::new(1),
                    feedback: ParameterHandle::new(2),
                    width: ParameterHandle::new(3),
                    mix: ParameterHandle::new(4),
                },
            }),
        };
        let gate = CompiledProcessor {
            id: "gate".to_owned(),
            processor: CompiledProcessorKind::Gate(CompiledGateProcessor {
                hysteresis_db: 2.0,
                detector_attack_coeff: 0.0,
                detector_release_coeff: 0.0,
                attack_coeff: 0.0,
                hold_frames: 0,
                release_coeff: 0.0,
                detector: crate::ir::CompiledDynamicsDetector::SelfSignal,
                latency_frames: 48,
                external_input_alignment_frames: 0,
                parameters: CompiledGateParameters {
                    threshold_db: ParameterHandle::new(0),
                    range_db: ParameterHandle::new(1),
                },
            }),
        };

        assert_eq!(voice_processor_tail_frames(&[flanger, gate]), 144);
        assert_eq!(voice_processor_tail_frames(&[]), 0);
    }

    #[test]
    fn cosine_fade_matches_the_raised_cosine_curve() {
        let mut fade = CosineFade::new(1.0);
        fade.start(4);
        let gains: Vec<f32> = (0..4).map(|_| fade.next_gain()).collect();
        let expected = [1.0, 0.853_553_4, 0.5, 0.146_446_6];
        for (gain, expected) in gains.iter().zip(expected) {
            assert!((gain - expected).abs() < 1.0e-6);
        }
        assert_eq!(fade.frames_until_target(), None);
    }

    #[test]
    fn vector_weight_scales_linear_gain_after_db_conversion() {
        let gain = linear_gain_span(ValueSpan::linear(-20.0, -20.0), ValueSpan::linear(0.5, 0.5));

        assert!((gain.start - 0.05).abs() < 1.0e-6);
        assert!((gain.end - 0.05).abs() < 1.0e-6);
    }

    #[test]
    fn lfo_waveforms_match_the_definition() {
        assert!(
            (crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Sine, 0.0)).abs()
                < 1.0e-6
        );
        assert!(
            (crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Sine, 0.25) - 1.0)
                .abs()
                < 1.0e-6
        );
        assert!(
            (crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Sine, 0.5)).abs()
                < 1.0e-6
        );
        assert!(
            (crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Triangle, 0.0)
                + 1.0)
                .abs()
                < 1.0e-6
        );
        assert!(
            crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Triangle, 0.5) - 1.0
                < 1.0e-6
        );
        assert!(
            (crate::source::lfo_value(sonalloy_schema::definition::LfoWaveform::Triangle, 1.0)
                + 1.0)
                .abs()
                < 1.0e-6
        );
    }

    #[test]
    fn triangle_boundary_is_sample_accurate() {
        assert_eq!(
            crate::source::triangle_boundary(
                0.0,
                1.0,
                sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                48_000.0,
                120.0,
                30_000
            ),
            Some(24_000)
        );
        assert_eq!(
            crate::source::triangle_boundary(
                0.5,
                1.0,
                sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                48_000.0,
                120.0,
                128
            ),
            Some(128)
        );
        assert_eq!(
            crate::source::triangle_boundary(
                0.9,
                1.0,
                sonalloy_schema::definition::ModulationRateUnit::PerSecond,
                48_000.0,
                120.0,
                128
            ),
            Some(128)
        );
    }

    #[test]
    fn smooth_step_preserves_bipolar_sign() {
        assert!(
            (curve_value(
                0.5,
                sonalloy_schema::definition::ModulationCurve::SmoothStep
            ) - 0.5)
                .abs()
                < 1.0e-6
        );
        assert!(
            (curve_value(
                -0.5,
                sonalloy_schema::definition::ModulationCurve::SmoothStep
            ) + 0.5)
                .abs()
                < 1.0e-6
        );
        assert!(
            (curve_value(
                -1.0,
                sonalloy_schema::definition::ModulationCurve::SmoothStep
            ) + 1.0)
                .abs()
                < 1.0e-6
        );
    }

    #[test]
    fn random_mix_is_stable_and_bipolar() {
        let source_hash = crate::ir::source_id_hash("voice_pan");
        let value = crate::source::deterministic_random(8128, 60, source_hash, 0);
        assert!((value - 0.094_552_636).abs() < 1.0e-6);
        assert!((-1.0..=1.0).contains(&value));
        assert!(
            (value - crate::source::deterministic_random(8128, 60, source_hash, 0)).abs()
                < f32::EPSILON
        );
        assert!(
            (value - crate::source::deterministic_random(8129, 60, source_hash, 0)).abs()
                > f32::EPSILON
        );
        assert!(
            (value - crate::source::deterministic_random(8128, 61, source_hash, 0)).abs()
                > f32::EPSILON
        );
        assert!(
            (value
                - crate::source::deterministic_random(
                    8128,
                    60,
                    crate::ir::source_id_hash("other_pan"),
                    0
                ))
            .abs()
                > f32::EPSILON
        );
    }

    #[test]
    fn layer_delay_compensation_preserves_the_declared_frame_delay() {
        let mut delay = LayerDelayCompensation::new(2);
        assert_eq!(delay.process(1.0, -1.0), (0.0, 0.0));
        assert_eq!(delay.process(2.0, -2.0), (0.0, 0.0));
        assert_eq!(delay.process(3.0, -3.0), (1.0, -1.0));
        assert_eq!(delay.process_silence(), (2.0, -2.0));
        assert_eq!(delay.process_silence(), (3.0, -3.0));
        assert!(!delay.has_pending());
    }

    #[test]
    fn layer_delay_compensation_can_change_for_the_selected_generator() {
        let mut delay = LayerDelayCompensation::new(2);
        delay.set_delay_frames(1);
        assert_eq!(delay.process(1.0, -1.0), (0.0, 0.0));
        assert_eq!(delay.process_silence(), (1.0, -1.0));

        delay.set_delay_frames(0);
        assert_eq!(delay.process(2.0, -2.0), (2.0, -2.0));
        assert!(!delay.has_pending());
    }
}
