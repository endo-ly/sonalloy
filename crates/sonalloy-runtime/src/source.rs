//! Runtime state and advancement for voice-scoped modulation sources.

use crate::ir::{
    CompiledLfo, CompiledMseg, CompiledSampleHold, CompiledSmoothRandom, CompiledStep,
    CompiledVoiceSource,
};
use crate::process::{NoteId, ProcessError};
use sonalloy_schema::definition::{
    LfoPhaseMode, ModulationDurationUnit, ModulationRateUnit, ModulationSegmentCurve,
};

use super::adsr::AdsrRuntime;
use super::modulation::ValueSpan;
use super::random::{bipolar_f32, splitmix64_finalizer, unit_f32};
use super::smoothing::{ExponentialSmoother, settling_tau};

/// Time in which note-dependent sources settle across a legato transition.
const LEGATO_SOURCE_SETTLE_SECONDS: f64 = 0.010;

const LFO_PHASE_SALT: u64 = 0x4C46_4F5F_5048_4153;

/// Mutable state for one compiled voice source.
#[derive(Clone)]
enum VoiceSourceRuntime {
    /// Note velocity.
    Velocity(ExponentialSmoother),
    /// MIDI key tracking.
    KeyTracking(ExponentialSmoother),
    /// Periodic oscillator phase.
    Lfo { phase: f32 },
    /// Note lifecycle envelope.
    Envelope(AdsrRuntime),
    /// Note-scoped fixed value.
    Random(ExponentialSmoother),
    /// Multi-segment envelope state.
    Mseg(MsegRuntime),
    /// Held step sequence state.
    Step {
        phase: f64,
        step_index: u64,
        slew: ExponentialSmoother,
    },
    /// Sample-and-hold state.
    SampleHold {
        phase: f64,
        step_index: u64,
        slew: ExponentialSmoother,
    },
    /// Smooth-random state.
    SmoothRandom(SmoothRandomRuntime),
}

/// State of an MSEG source.
#[derive(Clone)]
struct MsegRuntime {
    segment: usize,
    position: f64,
    start_value: f32,
    value: f32,
    released: bool,
}

/// State of an interpolated random source.
#[derive(Clone)]
struct SmoothRandomRuntime {
    index: u64,
    position: f64,
    current: f32,
    next: f32,
}

/// Timing shared by every voice source during one render span.
#[derive(Clone, Copy)]
pub(crate) struct SourceTiming {
    pub(crate) sample_rate: f64,
    pub(crate) tempo_bpm: f64,
    pub(crate) note_id: NoteId,
}

/// One linear piece of a source, together with the source state at its end.
struct SourceSegment {
    ahead: VoiceSourceRuntime,
    timing: SourceTiming,
    values: ValueSpan,
    length: usize,
    consumed: usize,
}

impl SourceSegment {
    fn current(&self) -> f32 {
        self.values.value_at(self.consumed, self.length)
    }
}

/// A voice source rendered as linear segments whose knots do not depend on how a block is split.
///
/// A segment ends at the control grid or at the source's own discontinuity, whichever comes
/// first. Cutting a segment only consumes part of it, so the source state always advances by
/// whole segments except when a note event or a tempo change interrupts one.
pub(crate) struct SegmentedVoiceSource {
    state: VoiceSourceRuntime,
    segment: Option<SourceSegment>,
}

impl SegmentedVoiceSource {
    pub(crate) fn new(source: &CompiledVoiceSource) -> Self {
        Self {
            state: VoiceSourceRuntime::new(source),
            segment: None,
        }
    }

    /// Reset state before a new voice assignment.
    pub(crate) fn reset(&mut self, source: &CompiledVoiceSource) {
        *self = Self::new(source);
    }

    /// Restart note lifecycle sources for a connected note.
    pub(crate) fn retrigger(
        &mut self,
        source: &CompiledVoiceSource,
        note: NoteId,
    ) -> Result<(), ProcessError> {
        self.interrupt(source)?;
        self.state.retrigger(source, note);
        Ok(())
    }

    /// Apply a fresh note transition.
    pub(crate) fn note_on(
        &mut self,
        source: &CompiledVoiceSource,
        note: NoteId,
        note_number: u8,
        velocity: u8,
    ) {
        self.segment = None;
        self.state.note_on(source, note, note_number, velocity);
    }

    /// Update note-dependent controls without restarting time state.
    pub(crate) fn transition_note(
        &mut self,
        source: &CompiledVoiceSource,
        note: NoteId,
        note_number: u8,
        velocity: u8,
        sample_rate: f64,
    ) -> Result<(), ProcessError> {
        self.interrupt(source)?;
        self.state
            .transition_note(source, note, note_number, velocity, sample_rate);
        Ok(())
    }

    /// Update note-off lifecycle state.
    pub(crate) fn note_off(&mut self, source: &CompiledVoiceSource) -> Result<(), ProcessError> {
        self.interrupt(source)?;
        self.state.note_off();
        Ok(())
    }

    /// End a segment that was opened at another tempo.
    pub(crate) fn follow_tempo(
        &mut self,
        source: &CompiledVoiceSource,
        tempo_bpm: f64,
    ) -> Result<(), ProcessError> {
        if self
            .segment
            .as_ref()
            .is_some_and(|segment| segment.timing.tempo_bpm.total_cmp(&tempo_bpm).is_ne())
        {
            self.interrupt(source)?;
        }
        Ok(())
    }

    /// Return the value rendered at the current frame.
    #[must_use]
    pub(crate) fn current_value(&self, source: &CompiledVoiceSource) -> Option<f32> {
        self.segment
            .as_ref()
            .map(SourceSegment::current)
            .or_else(|| self.state.current_value(source))
    }

    /// Return the duration of the active envelope segment, in frames.
    pub(crate) fn current_segment_samples(&self, source: &CompiledVoiceSource) -> Option<usize> {
        self.state.current_segment_samples(source)
    }

    /// Return the frames left before the next segment knot, bounded by `remaining`.
    pub(crate) fn frames_until_knot(
        &self,
        source: &CompiledVoiceSource,
        timing: SourceTiming,
        remaining: usize,
    ) -> usize {
        self.segment.as_ref().map_or_else(
            || {
                self.state
                    .frames_until_boundary(source, timing.sample_rate, timing.tempo_bpm, remaining)
                    .unwrap_or(remaining)
            },
            |segment| (segment.length - segment.consumed).min(remaining),
        )
    }

    /// Render `frames` of the current segment, opening one that reaches at most `to_grid`.
    ///
    /// `frames` must not pass the knot reported by [`Self::frames_until_knot`].
    pub(crate) fn advance(
        &mut self,
        source: &CompiledVoiceSource,
        frames: usize,
        to_grid: usize,
        timing: SourceTiming,
    ) -> Result<ValueSpan, ProcessError> {
        let mut segment = match self.segment.take() {
            Some(segment) => segment,
            None => self.open_segment(source, to_grid, timing)?,
        };
        debug_assert!(frames <= segment.length - segment.consumed);
        let start = segment.current();
        segment.consumed += frames;
        let end = segment.current();
        if segment.consumed == segment.length {
            self.state = segment.ahead;
        } else {
            self.segment = Some(segment);
        }
        Ok(ValueSpan::linear(start, end))
    }

    fn open_segment(
        &self,
        source: &CompiledVoiceSource,
        to_grid: usize,
        timing: SourceTiming,
    ) -> Result<SourceSegment, ProcessError> {
        let length = self
            .state
            .frames_until_boundary(source, timing.sample_rate, timing.tempo_bpm, to_grid)
            .unwrap_or(to_grid);
        let mut ahead = self.state.clone();
        let values = ahead.advance(
            source,
            length,
            timing.sample_rate,
            timing.tempo_bpm,
            timing.note_id,
        )?;
        Ok(SourceSegment {
            ahead,
            timing,
            values,
            length,
            consumed: 0,
        })
    }

    /// Bring the source state to the current frame and drop the rest of the segment.
    fn interrupt(&mut self, source: &CompiledVoiceSource) -> Result<(), ProcessError> {
        let Some(segment) = self.segment.take() else {
            return Ok(());
        };
        self.state.advance(
            source,
            segment.consumed,
            segment.timing.sample_rate,
            segment.timing.tempo_bpm,
            segment.timing.note_id,
        )?;
        Ok(())
    }
}

impl VoiceSourceRuntime {
    /// Build source state from an immutable compiled source.
    fn new(source: &CompiledVoiceSource) -> Self {
        match source {
            CompiledVoiceSource::Velocity => Self::Velocity(ExponentialSmoother::new(0.0)),
            CompiledVoiceSource::KeyTracking => Self::KeyTracking(ExponentialSmoother::new(-1.0)),
            CompiledVoiceSource::Lfo(value) => Self::Lfo { phase: value.phase },
            CompiledVoiceSource::Envelope(value) => {
                Self::Envelope(AdsrRuntime::new(value.envelope))
            }
            CompiledVoiceSource::Random(_) => Self::Random(ExponentialSmoother::new(0.0)),
            CompiledVoiceSource::Mseg(value) => Self::Mseg(MsegRuntime {
                segment: 0,
                position: 0.0,
                start_value: value.initial_value,
                value: value.initial_value,
                released: false,
            }),
            CompiledVoiceSource::Step(value) => Self::Step {
                phase: 0.0,
                step_index: 0,
                slew: ExponentialSmoother::new(value.values[0]),
            },
            CompiledVoiceSource::SampleHold(_) => Self::SampleHold {
                phase: 0.0,
                step_index: 0,
                slew: ExponentialSmoother::new(0.0),
            },
            CompiledVoiceSource::SmoothRandom(_) => Self::SmoothRandom(SmoothRandomRuntime {
                index: 0,
                position: 0.0,
                current: 0.0,
                next: 0.0,
            }),
        }
    }

    /// Restart note lifecycle sources for a connected note without resetting free-running state.
    fn retrigger(&mut self, source: &CompiledVoiceSource, note: NoteId) {
        match (source, self) {
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => envelope.retrigger(),
            (CompiledVoiceSource::Lfo(value), Self::Lfo { phase }) => {
                restart_lfo_phase(value, phase, note);
            }
            _ => {}
        }
    }

    /// Apply a fresh note transition.
    fn note_on(
        &mut self,
        source: &CompiledVoiceSource,
        note: NoteId,
        note_number: u8,
        velocity: u8,
    ) {
        match (source, self) {
            (CompiledVoiceSource::Velocity, Self::Velocity(value)) => {
                value.reset(f32::from(velocity) / 127.0);
            }
            (CompiledVoiceSource::KeyTracking, Self::KeyTracking(value)) => {
                value.reset(f32::from(note_number) / 127.0 * 2.0 - 1.0);
            }
            (CompiledVoiceSource::Lfo(value), Self::Lfo { phase }) => {
                restart_lfo_phase(value, phase, note);
            }
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => envelope.note_on(),
            (CompiledVoiceSource::Random(value), Self::Random(random)) => {
                random.reset(deterministic_random(value.seed, note, value.source_hash, 0));
            }
            (CompiledVoiceSource::Mseg(value), Self::Mseg(state)) => {
                state.segment = 0;
                state.position = 0.0;
                state.start_value = value.initial_value;
                state.value = value.initial_value;
                state.released = false;
            }
            (
                CompiledVoiceSource::Step(value),
                Self::Step {
                    phase,
                    step_index,
                    slew,
                },
            ) => {
                *phase = 0.0;
                *step_index = 0;
                slew.reset(value.values[0]);
            }
            (
                CompiledVoiceSource::SampleHold(value),
                Self::SampleHold {
                    phase,
                    step_index,
                    slew,
                },
            ) => {
                *phase = 0.0;
                *step_index = 0;
                slew.reset(deterministic_random(value.seed, note, value.source_hash, 0));
            }
            (CompiledVoiceSource::SmoothRandom(value), Self::SmoothRandom(state)) => {
                state.index = 0;
                state.position = 0.0;
                state.current = deterministic_random(value.seed, note, value.source_hash, 0);
                state.next = deterministic_random(value.seed, note, value.source_hash, 1);
            }
            _ => {}
        }
    }

    /// Update note-dependent controls without restarting time state.
    fn transition_note(
        &mut self,
        source: &CompiledVoiceSource,
        note: NoteId,
        note_number: u8,
        velocity: u8,
        sample_rate: f64,
    ) {
        match (source, self) {
            (CompiledVoiceSource::Velocity, Self::Velocity(value)) => value.set_target_tau(
                f32::from(velocity) / 127.0,
                settling_tau(LEGATO_SOURCE_SETTLE_SECONDS),
                sample_rate,
            ),
            (CompiledVoiceSource::KeyTracking, Self::KeyTracking(value)) => value.set_target_tau(
                f32::from(note_number) / 127.0 * 2.0 - 1.0,
                settling_tau(LEGATO_SOURCE_SETTLE_SECONDS),
                sample_rate,
            ),
            (CompiledVoiceSource::Random(value), Self::Random(random)) => random.set_target_tau(
                deterministic_random(value.seed, note, value.source_hash, 0),
                settling_tau(LEGATO_SOURCE_SETTLE_SECONDS),
                sample_rate,
            ),
            _ => {}
        }
    }

    /// Update note-off lifecycle state.
    fn note_off(&mut self) {
        match self {
            Self::Envelope(envelope) => envelope.note_off(),
            Self::Mseg(state) => state.released = true,
            _ => {}
        }
    }

    /// Return the current source value.
    fn current_value(&self, source: &CompiledVoiceSource) -> Option<f32> {
        match (source, self) {
            (CompiledVoiceSource::Velocity, Self::Velocity(value))
            | (CompiledVoiceSource::KeyTracking, Self::KeyTracking(value))
            | (CompiledVoiceSource::Random(_), Self::Random(value)) => Some(value.current()),
            (CompiledVoiceSource::Lfo(value), Self::Lfo { phase }) => {
                Some(lfo_value(value.waveform, *phase))
            }
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => {
                Some(envelope.current_value())
            }
            (CompiledVoiceSource::Mseg(_), Self::Mseg(state)) => Some(state.value),
            (CompiledVoiceSource::Step(_), Self::Step { slew, .. })
            | (CompiledVoiceSource::SampleHold(_), Self::SampleHold { slew, .. }) => {
                Some(slew.current())
            }
            (CompiledVoiceSource::SmoothRandom(_), Self::SmoothRandom(state)) => {
                Some(smooth_value(state.current, state.next, state.position))
            }
            _ => None,
        }
    }

    /// Return the duration of the active envelope segment, in frames.
    fn current_segment_samples(&self, source: &CompiledVoiceSource) -> Option<usize> {
        match (source, self) {
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => {
                envelope.current_segment_samples()
            }
            _ => None,
        }
    }

    /// Return the next discontinuity in the source, in frames.
    fn frames_until_boundary(
        &self,
        source: &CompiledVoiceSource,
        sample_rate: f64,
        tempo_bpm: f64,
        remaining: usize,
    ) -> Option<usize> {
        let frames = match (source, self) {
            (CompiledVoiceSource::Lfo(value), Self::Lfo { phase })
                if value.waveform == sonalloy_schema::definition::LfoWaveform::Triangle =>
            {
                triangle_boundary(
                    f64::from(*phase),
                    value.rate,
                    value.rate_unit,
                    sample_rate,
                    tempo_bpm,
                    remaining,
                )
            }
            (CompiledVoiceSource::Mseg(value), Self::Mseg(state)) => {
                state.segment_duration(value).map(|(duration, unit)| {
                    let seconds_per_unit = match unit {
                        ModulationDurationUnit::Seconds => 1.0,
                        ModulationDurationUnit::Beats => 60.0 / tempo_bpm,
                    };
                    ceil_positive_frames(
                        (duration - state.position).max(0.0) * seconds_per_unit * sample_rate,
                    )
                })
            }
            (CompiledVoiceSource::Step(value), Self::Step { phase, .. }) => {
                let seconds_per_step =
                    1.0 / rate_per_second(value.rate, value.rate_unit, tempo_bpm);
                Some(ceil_boundary_frames(
                    (1.0 - *phase) * seconds_per_step * sample_rate,
                ))
            }
            (CompiledVoiceSource::SampleHold(value), Self::SampleHold { phase, .. }) => {
                let seconds_per_step =
                    1.0 / rate_per_second(value.rate, value.rate_unit, tempo_bpm);
                Some(ceil_boundary_frames(
                    (1.0 - *phase) * seconds_per_step * sample_rate,
                ))
            }
            (CompiledVoiceSource::SmoothRandom(value), Self::SmoothRandom(state)) => {
                let seconds_per_step =
                    1.0 / rate_per_second(value.rate, value.rate_unit, tempo_bpm);
                Some(ceil_boundary_frames(
                    (1.0 - state.position) * seconds_per_step * sample_rate,
                ))
            }
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => {
                envelope.frames_until_segment_end()
            }
            _ => None,
        };
        frames.map(|value| value.max(1).min(remaining))
    }

    /// Advance the source and return its endpoint span.
    fn advance(
        &mut self,
        source: &CompiledVoiceSource,
        frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
        note: NoteId,
    ) -> Result<ValueSpan, ProcessError> {
        if frames == 0 {
            return Ok(ValueSpan::linear(
                self.current_value(source).unwrap_or(0.0),
                self.current_value(source).unwrap_or(0.0),
            ));
        }
        let start = self.current_value(source).unwrap_or(0.0);
        let end = match (source, self) {
            (CompiledVoiceSource::Velocity, Self::Velocity(value))
            | (CompiledVoiceSource::KeyTracking, Self::KeyTracking(value))
            | (CompiledVoiceSource::Random(_), Self::Random(value)) => value.span(frames).1,
            (CompiledVoiceSource::Lfo(value), Self::Lfo { phase }) => {
                let increment = rate_per_second(value.rate, value.rate_unit, tempo_bpm)
                    * frames_as_f64(frames)
                    / sample_rate;
                if !increment.is_finite() {
                    return Err(ProcessError::InvalidMusicalTime);
                }
                #[allow(clippy::cast_possible_truncation)]
                let next_phase = (f64::from(*phase) + increment).fract() as f32;
                *phase = next_phase;
                lfo_value(value.waveform, next_phase)
            }
            (CompiledVoiceSource::Envelope(_), Self::Envelope(envelope)) => envelope.span(frames).1,
            (CompiledVoiceSource::Mseg(value), Self::Mseg(state)) => {
                state.advance(value, frames, sample_rate, tempo_bpm)
            }
            (
                CompiledVoiceSource::Step(value),
                Self::Step {
                    phase,
                    step_index,
                    slew,
                },
            ) => advance_step(
                value,
                phase,
                step_index,
                slew,
                frames,
                sample_rate,
                tempo_bpm,
            ),
            (
                CompiledVoiceSource::SampleHold(value),
                Self::SampleHold {
                    phase,
                    step_index,
                    slew,
                },
            ) => advance_sample_hold(
                value,
                phase,
                step_index,
                slew,
                frames,
                sample_rate,
                tempo_bpm,
                note,
            ),
            (CompiledVoiceSource::SmoothRandom(value), Self::SmoothRandom(state)) => {
                state.advance(value, frames, sample_rate, tempo_bpm, note);
                smooth_value(state.current, state.next, state.position)
            }
            _ => start,
        };
        if !end.is_finite() {
            return Err(ProcessError::InvalidMusicalTime);
        }
        Ok(ValueSpan::linear(start, end))
    }
}

impl MsegRuntime {
    fn segment_duration(&self, source: &CompiledMseg) -> Option<(f64, ModulationDurationUnit)> {
        source
            .segments
            .get(self.segment)
            .map(|segment| (f64::from(segment.duration), segment.duration_unit))
    }

    fn advance(
        &mut self,
        source: &CompiledMseg,
        frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
    ) -> f32 {
        let mut remaining_seconds = frames_as_f64(frames) / sample_rate;
        while remaining_seconds > 0.0 {
            let Some(segment) = source.segments.get(self.segment) else {
                return self.value;
            };
            let unit_seconds = match segment.duration_unit {
                ModulationDurationUnit::Seconds => 1.0,
                ModulationDurationUnit::Beats => 60.0 / tempo_bpm,
            };
            let duration_seconds = f64::from(segment.duration) * unit_seconds;
            let remaining_segment = (duration_seconds - self.position * unit_seconds).max(0.0);
            if remaining_segment <= f64::EPSILON {
                self.finish_segment(source);
                continue;
            }
            let consumed = remaining_seconds.min(remaining_segment);
            self.position += consumed / unit_seconds;
            let progress = (self.position / f64::from(segment.duration)).clamp(0.0, 1.0);
            self.value =
                interpolate_segment(self.start_value, segment.target, progress, segment.curve);
            remaining_seconds -= consumed;
            if remaining_segment - consumed <= f64::EPSILON {
                self.value = segment.target;
                self.finish_segment(source);
            }
        }
        self.value
    }

    fn finish_segment(&mut self, source: &CompiledMseg) {
        self.start_value = self.value;
        self.position = 0.0;
        let next = self.segment.saturating_add(1);
        self.segment = match source.loop_range {
            Some((start, end)) if !self.released && next >= end => start,
            Some((_, end)) if self.released && self.segment < end => end,
            _ => next,
        };
    }
}

fn restart_lfo_phase(lfo: &CompiledLfo, phase: &mut f32, note: NoteId) {
    match lfo.phase_mode {
        LfoPhaseMode::Reset => *phase = lfo.phase,
        LfoPhaseMode::FreeRun => {}
        LfoPhaseMode::RandomDeterministic => {
            *phase = unit_f32(splitmix64_finalizer(
                note ^ lfo.source_hash ^ LFO_PHASE_SALT,
            ));
        }
    }
}

fn advance_step(
    source: &CompiledStep,
    phase: &mut f64,
    step_index: &mut u64,
    slew: &mut ExponentialSmoother,
    frames: usize,
    sample_rate: f64,
    tempo_bpm: f64,
) -> f32 {
    let increment = rate_per_second(source.rate, source.rate_unit, tempo_bpm) / sample_rate;
    advance_stepped(
        SteppedTimeline {
            phase,
            step_index,
            slew,
            increment,
            slew_seconds: source.slew_seconds,
            sample_rate,
        },
        frames,
        |index| step_value(source, index),
    )
}

#[allow(clippy::too_many_arguments)]
fn advance_sample_hold(
    source: &CompiledSampleHold,
    phase: &mut f64,
    step_index: &mut u64,
    slew: &mut ExponentialSmoother,
    frames: usize,
    sample_rate: f64,
    tempo_bpm: f64,
    note: NoteId,
) -> f32 {
    let increment = rate_per_second(source.rate, source.rate_unit, tempo_bpm) / sample_rate;
    advance_stepped(
        SteppedTimeline {
            phase,
            step_index,
            slew,
            increment,
            slew_seconds: source.slew_seconds,
            sample_rate,
        },
        frames,
        |index| deterministic_random(source.seed, note, source.source_hash, index),
    )
}

/// Mutable state and timing shared by held step sources.
struct SteppedTimeline<'a> {
    phase: &'a mut f64,
    step_index: &'a mut u64,
    slew: &'a mut ExponentialSmoother,
    increment: f64,
    slew_seconds: f32,
    sample_rate: f64,
}

/// Advance a held step source by `frames`, slewing toward `value_at(step)` at each boundary.
fn advance_stepped(
    timeline: SteppedTimeline<'_>,
    frames: usize,
    value_at: impl Fn(u64) -> f32,
) -> f32 {
    let SteppedTimeline {
        phase,
        step_index,
        slew,
        increment,
        slew_seconds,
        sample_rate,
    } = timeline;
    if increment <= 0.0 || !increment.is_finite() {
        return slew.current();
    }
    let mut remaining = frames;
    while remaining > 0 {
        let to_boundary = frames_to_boundary(*phase, increment);
        let chunk = to_boundary.min(remaining);
        slew.span(chunk);
        remaining -= chunk;
        if chunk == to_boundary {
            let total = *phase + frames_as_f64(chunk) * increment;
            let steps = whole_steps_as_u64(total + 1.0e-9).max(1);
            let rest = total - steps_as_f64_u64(steps);
            *phase = if rest.abs() < 1.0e-9 {
                0.0
            } else {
                rest.clamp(0.0, 1.0 - f64::EPSILON)
            };
            *step_index = step_index.saturating_add(steps);
            set_step_target(slew, value_at(*step_index), slew_seconds, sample_rate);
        } else {
            *phase += frames_as_f64(chunk) * increment;
        }
    }
    slew.current()
}

fn step_value(source: &CompiledStep, index: u64) -> f32 {
    let length = source.values.len() as u64;
    #[allow(clippy::cast_possible_truncation)]
    {
        source.values[(index % length) as usize]
    }
}

fn frames_to_boundary(phase: f64, increment: f64) -> usize {
    ceil_boundary_frames((1.0 - phase).max(f64::EPSILON) / increment).max(1)
}

fn set_step_target(
    slew: &mut ExponentialSmoother,
    value: f32,
    slew_seconds: f32,
    sample_rate: f64,
) {
    if slew_seconds <= 0.0 {
        slew.reset(value);
    } else {
        slew.set_target_tau(value, settling_tau(f64::from(slew_seconds)), sample_rate);
    }
}

impl SmoothRandomRuntime {
    fn advance(
        &mut self,
        source: &CompiledSmoothRandom,
        frames: usize,
        sample_rate: f64,
        tempo_bpm: f64,
        note: NoteId,
    ) {
        let rate = rate_per_second(source.rate, source.rate_unit, tempo_bpm);
        let total = self.position + frames_as_f64(frames) * rate / sample_rate;
        let steps = whole_steps_as_u64(total + 1.0e-12);
        self.position = normalized_step_position(total, steps_as_f64_u64(steps));
        for _ in 0..steps {
            self.index = self.index.saturating_add(1);
            self.current = self.next;
            self.next = deterministic_random(source.seed, note, source.source_hash, self.index + 1);
        }
    }
}

pub(super) fn rate_per_second(rate: f32, unit: ModulationRateUnit, tempo_bpm: f64) -> f64 {
    match unit {
        ModulationRateUnit::PerSecond => f64::from(rate),
        ModulationRateUnit::PerBeat => f64::from(rate) * tempo_bpm / 60.0,
    }
}

pub(super) fn triangle_boundary(
    phase: f64,
    rate: f32,
    unit: ModulationRateUnit,
    sample_rate: f64,
    tempo_bpm: f64,
    remaining: usize,
) -> Option<usize> {
    let increment = rate_per_second(rate, unit, tempo_bpm) / sample_rate;
    if increment <= 0.0 || !increment.is_finite() {
        return None;
    }
    let phase = phase.rem_euclid(1.0);
    let next = if phase < 0.5 { 0.5 } else { 1.0 };
    Some(
        ceil_positive_frames((next - phase) / increment)
            .max(1)
            .min(remaining),
    )
}

#[allow(clippy::cast_precision_loss)]
fn frames_as_f64(frames: usize) -> f64 {
    frames as f64
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn ceil_positive_frames(value: f64) -> usize {
    if !value.is_finite() {
        return usize::MAX;
    }
    value.max(0.0).ceil() as usize
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn ceil_boundary_frames(value: f64) -> usize {
    if !value.is_finite() {
        return usize::MAX;
    }
    let nearest_integer = value.round();
    let value = if (value - nearest_integer).abs() <= 1.0e-9 {
        nearest_integer
    } else {
        value
    };
    value.max(0.0).ceil() as usize
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole_steps_as_u64(value: f64) -> u64 {
    value.max(0.0).floor() as u64
}

#[allow(clippy::cast_precision_loss)]
fn steps_as_f64_u64(steps: u64) -> f64 {
    steps as f64
}

fn normalized_step_position(total: f64, steps: f64) -> f64 {
    (total - steps).max(0.0).clamp(0.0, 1.0 - f64::EPSILON)
}

pub(super) fn lfo_value(waveform: sonalloy_schema::definition::LfoWaveform, phase: f32) -> f32 {
    match waveform {
        sonalloy_schema::definition::LfoWaveform::Sine => (std::f32::consts::TAU * phase).sin(),
        sonalloy_schema::definition::LfoWaveform::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
    }
}

fn interpolate_segment(
    start: f32,
    target: f32,
    progress: f64,
    curve: ModulationSegmentCurve,
) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let progress = progress as f32;
    let progress = match curve {
        ModulationSegmentCurve::Linear => progress,
        ModulationSegmentCurve::SmoothStep => progress * progress * (3.0 - 2.0 * progress),
    };
    start + (target - start) * progress
}

fn smooth_value(current: f32, next: f32, position: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let position = position as f32;
    let position = position * position * (3.0 - 2.0 * position);
    current + (next - current) * position
}

pub(super) fn deterministic_random(seed: u64, note_id: NoteId, source_hash: u64, step: u64) -> f32 {
    bipolar_f32(splitmix64_finalizer(
        seed ^ note_id ^ source_hash ^ step.wrapping_mul(0x9E37_79B9_7F4A_7C15),
    ))
}

#[cfg(test)]
mod tests {
    use super::{VoiceSourceRuntime, deterministic_random};
    use crate::ir::{
        CompiledLfo, CompiledMseg, CompiledMsegSegment, CompiledRandom, CompiledSampleHold,
        CompiledSmoothRandom, CompiledStep, CompiledVoiceSource,
    };
    use sonalloy_schema::definition::{
        LfoPhaseMode, LfoWaveform, ModulationDurationUnit, ModulationRateUnit,
        ModulationSegmentCurve,
    };

    #[test]
    fn step_source_holds_values_until_its_boundary() {
        let source = CompiledVoiceSource::Step(CompiledStep {
            values: vec![-1.0, 1.0].into_boxed_slice(),
            rate: 1.0,
            rate_unit: ModulationRateUnit::PerSecond,
            slew_seconds: 0.0,
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        assert_eq!(runtime.current_value(&source), Some(-1.0));
        assert_eq!(
            runtime.frames_until_boundary(&source, 10.0, 120.0, 10),
            Some(10)
        );
        let first_span = runtime
            .advance(&source, 9, 10.0, 120.0, 1)
            .expect("first step span");
        assert!((first_span.start + 1.0).abs() < f32::EPSILON);
        assert!((first_span.end + 1.0).abs() < f32::EPSILON);
        let second_span = runtime
            .advance(&source, 1, 10.0, 120.0, 1)
            .expect("second step span");
        assert!((second_span.start + 1.0).abs() < f32::EPSILON);
        assert!((second_span.end - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn stepped_boundary_rounding_does_not_accumulate_across_chunks() {
        let source = CompiledVoiceSource::Step(CompiledStep {
            values: vec![-1.0, 1.0].into_boxed_slice(),
            rate: 8.0,
            rate_unit: ModulationRateUnit::PerSecond,
            slew_seconds: 0.0,
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        for _ in 0..562 {
            runtime
                .advance(&source, 32, 48_000.0, 120.0, 1)
                .expect("step source advance");
        }

        assert_eq!(
            runtime.frames_until_boundary(&source, 48_000.0, 120.0, 32),
            Some(16)
        );
    }

    #[test]
    fn per_beat_lfo_uses_the_current_tempo() {
        let source = CompiledVoiceSource::Lfo(CompiledLfo {
            waveform: LfoWaveform::Sine,
            rate: 1.0,
            rate_unit: ModulationRateUnit::PerBeat,
            phase: 0.0,
            phase_mode: LfoPhaseMode::Reset,
            source_hash: 0,
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        runtime
            .advance(&source, 12_000, 48_000.0, 120.0, 1)
            .expect("first beat half");
        let half_beat = runtime.current_value(&source).expect("LFO value");
        runtime
            .advance(&source, 12_000, 48_000.0, 120.0, 1)
            .expect("first beat");
        let full_beat = runtime.current_value(&source).expect("LFO value");

        assert!(half_beat.abs() < 1e-6);
        assert!(full_beat.abs() < 1e-6);
    }

    #[test]
    fn mseg_release_exits_loop_after_the_current_segment() {
        let source = CompiledVoiceSource::Mseg(CompiledMseg {
            initial_value: 0.0,
            segments: vec![
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 0.25,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: -1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
            ]
            .into_boxed_slice(),
            loop_range: Some((0, 2)),
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("first segment midpoint");
        assert_eq!(runtime.current_value(&source), Some(0.5));
        runtime.note_off();
        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("finish current segment");
        assert_eq!(runtime.current_value(&source), Some(1.0));
        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("release path");
        assert_eq!(runtime.current_value(&source), Some(0.0));
    }

    #[test]
    fn mseg_release_skips_to_end_segment_when_note_off_precedes_loop() {
        let source = CompiledVoiceSource::Mseg(CompiledMseg {
            initial_value: 0.0,
            segments: vec![
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 0.5,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: -1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 0.25,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: -0.5,
                    curve: ModulationSegmentCurve::Linear,
                },
            ]
            .into_boxed_slice(),
            loop_range: Some((2, 4)),
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("intro segment midpoint");
        runtime.note_off();
        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("finish intro segment");
        assert_eq!(runtime.current_value(&source), Some(0.5));
        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("release segment");
        assert!((runtime.current_value(&source).expect("release value") - 0.0).abs() < 1.0e-6);
    }

    #[test]
    fn mseg_release_holds_value_when_loop_end_is_sequence_end() {
        let source = CompiledVoiceSource::Mseg(CompiledMseg {
            initial_value: 0.0,
            segments: vec![
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: 1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
                CompiledMsegSegment {
                    duration: 1.0,
                    duration_unit: ModulationDurationUnit::Seconds,
                    target: -1.0,
                    curve: ModulationSegmentCurve::Linear,
                },
            ]
            .into_boxed_slice(),
            loop_range: Some((0, 2)),
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 1, 60, 100);

        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("loop segment midpoint");
        runtime.note_off();
        runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("finish loop segment");
        assert_eq!(runtime.current_value(&source), Some(1.0));
        let span = runtime
            .advance(&source, 5, 10.0, 120.0, 1)
            .expect("sequence end");
        assert!((span.start - 1.0).abs() < 1.0e-6);
        assert!((span.end - 1.0).abs() < 1.0e-6);
        assert_eq!(runtime.current_value(&source), Some(1.0));
    }

    #[test]
    fn sample_hold_changes_at_the_boundary_without_a_ramp() {
        let source = CompiledVoiceSource::SampleHold(CompiledSampleHold {
            seed: 7,
            source_hash: 11,
            rate: 2.0,
            rate_unit: ModulationRateUnit::PerSecond,
            slew_seconds: 0.0,
        });
        let mut runtime = VoiceSourceRuntime::new(&source);
        runtime.note_on(&source, 42, 60, 100);
        let initial = runtime.current_value(&source).expect("initial value");

        let span = runtime
            .advance(&source, 500, 1_000.0, 120.0, 42)
            .expect("sample-and-hold advance");
        let next = deterministic_random(7, 42, 11, 1);

        assert!((span.start - initial).abs() <= f32::EPSILON);
        assert!((span.end - next).abs() <= f32::EPSILON);
        assert_eq!(runtime.current_value(&source), Some(next));
    }

    #[test]
    fn legato_transition_smooths_velocity_key_tracking_and_random() {
        let velocity = CompiledVoiceSource::Velocity;
        let key_tracking = CompiledVoiceSource::KeyTracking;
        let random = CompiledVoiceSource::Random(CompiledRandom {
            seed: 17,
            source_hash: 23,
        });
        for (source, target) in [
            (velocity, 20.0 / 127.0),
            (key_tracking, 72.0 / 127.0 * 2.0 - 1.0),
            (random, deterministic_random(17, 2, 23, 0)),
        ] {
            let mut runtime = VoiceSourceRuntime::new(&source);
            runtime.note_on(&source, 1, 60, 100);
            let before = runtime.current_value(&source).expect("initial value");
            runtime.transition_note(&source, 2, 72, 20, 48_000.0);
            assert_eq!(runtime.current_value(&source).expect("held value"), before);
            let span = runtime
                .advance(&source, 1, 48_000.0, 120.0, 2)
                .expect("first smoothed frame");
            let step = target - before;
            assert!(
                (span.end - before).abs() < step.abs() * 0.02,
                "first frame moved too far: {} vs {}",
                span.end,
                before
            );
            runtime
                .advance(&source, 479, 48_000.0, 120.0, 2)
                .expect("ten millisecond transition");
            let after = runtime.current_value(&source).expect("settled value");
            assert!(
                (after - target).abs() < step.abs() * 0.06,
                "ten milliseconds did not settle: {after} vs {target}"
            );
        }
    }

    fn slewed_step() -> CompiledVoiceSource {
        CompiledVoiceSource::Step(CompiledStep {
            values: vec![-1.0, 1.0].into_boxed_slice(),
            rate: 100.0,
            rate_unit: ModulationRateUnit::PerSecond,
            slew_seconds: 0.02,
        })
    }

    #[test]
    fn step_slew_eliminates_step_discontinuity() {
        let step = slewed_step();
        let mut runtime = VoiceSourceRuntime::new(&step);
        runtime.note_on(&step, 1, 60, 100);
        let mut previous = runtime.current_value(&step).expect("initial step value");
        let mut max_delta = 0.0_f32;
        for _ in 0..480 {
            let span = runtime
                .advance(&step, 4, 48_000.0, 120.0, 1)
                .expect("step advance");
            let mut stepper = span.stepper(4);
            for _ in 0..4 {
                let value = stepper.next_value();
                max_delta = max_delta.max((value - previous).abs());
                previous = value;
            }
        }
        assert!(max_delta < 0.05, "max delta {max_delta}");
    }

    #[test]
    fn step_slew_is_block_size_independent() {
        let step = slewed_step();
        let trajectory = |block: usize| {
            let mut runtime = VoiceSourceRuntime::new(&step);
            runtime.note_on(&step, 1, 60, 100);
            let mut remaining = 960;
            while remaining > 0 {
                let chunk = block.min(remaining);
                runtime
                    .advance(&step, chunk, 48_000.0, 120.0, 1)
                    .expect("step advance");
                remaining -= chunk;
            }
            runtime.current_value(&step).expect("step value")
        };
        let reference = trajectory(16);
        for block in [17, 64, 256] {
            let candidate = trajectory(block);
            assert!(
                (candidate - reference).abs() <= 1.0e-6,
                "{candidate} vs {reference}"
            );
        }
    }

    #[test]
    fn random_sources_are_deterministic_per_note() {
        let sample_hold = CompiledVoiceSource::SampleHold(CompiledSampleHold {
            seed: 7,
            source_hash: 11,
            rate: 2.0,
            rate_unit: ModulationRateUnit::PerSecond,
            slew_seconds: 0.0,
        });
        let smooth_random = CompiledVoiceSource::SmoothRandom(CompiledSmoothRandom {
            seed: 13,
            source_hash: 17,
            rate: 2.0,
            rate_unit: ModulationRateUnit::PerSecond,
        });
        let mut sample_a = VoiceSourceRuntime::new(&sample_hold);
        let mut sample_b = VoiceSourceRuntime::new(&sample_hold);
        let mut smooth_a = VoiceSourceRuntime::new(&smooth_random);
        let mut smooth_b = VoiceSourceRuntime::new(&smooth_random);
        sample_a.note_on(&sample_hold, 42, 60, 100);
        sample_b.note_on(&sample_hold, 42, 60, 100);
        smooth_a.note_on(&smooth_random, 42, 60, 100);
        smooth_b.note_on(&smooth_random, 42, 60, 100);

        sample_a
            .advance(&sample_hold, 1_000, 1_000.0, 120.0, 42)
            .expect("sample-and-hold advance");
        sample_b
            .advance(&sample_hold, 1_000, 1_000.0, 120.0, 42)
            .expect("sample-and-hold advance");
        smooth_a
            .advance(&smooth_random, 1_000, 1_000.0, 120.0, 42)
            .expect("smooth-random advance");
        smooth_b
            .advance(&smooth_random, 1_000, 1_000.0, 120.0, 42)
            .expect("smooth-random advance");

        assert_eq!(
            sample_a.current_value(&sample_hold),
            sample_b.current_value(&sample_hold)
        );
        assert_eq!(
            smooth_a.current_value(&smooth_random),
            smooth_b.current_value(&smooth_random)
        );
        assert!(
            sample_a
                .current_value(&sample_hold)
                .expect("sample value")
                .is_finite()
        );
        assert!(
            smooth_a
                .current_value(&smooth_random)
                .expect("smooth value")
                .is_finite()
        );
    }
}
