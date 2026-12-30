use std::sync::Arc;

use thiserror::Error;

use sonalloy_runtime::audio::{PreparedAudio, PreparedAudioChannels};
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::process::{
    DEFAULT_TIME_SIGNATURE, InstrumentProcessor, ProcessBlock, ProcessContext, ProcessError,
    ProcessEvent, ProcessSpec, ScheduledEvent, TimeSignature,
};
use sonalloy_runtime::trace::{TraceCollector, TraceError, TraceReport, TraceRequest};
use sonalloy_runtime::{InstrumentRuntime, SineRuntime};

const U64_LIMIT_AS_F64: f64 = 18_446_744_073_709_551_616.0;

/// The default tempo used by renders without an explicit tempo.
pub const DEFAULT_TEMPO_BPM: f64 = 120.0;

/// An offline render request expressed in exact frame counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderRequest {
    /// Sample rate in Hz.
    pub sample_rate: f64,
    /// Maximum process block size.
    pub block_size: usize,
    /// Main render duration in frames.
    pub duration_frames: u64,
    /// Additional frames rendered after the main duration.
    pub tail_frames: u64,
}

impl RenderRequest {
    /// Validate the request and return its total output length.
    ///
    /// # Errors
    ///
    /// Returns an error when the sample rate, block size, or total frame count is invalid.
    pub fn total_frames(self) -> Result<u64, RenderError> {
        if !self.sample_rate.is_finite() || self.sample_rate <= 0.0 {
            return Err(RenderError::InvalidSampleRate);
        }
        if self.sample_rate.fract() != 0.0 || self.sample_rate > f64::from(u32::MAX) {
            return Err(RenderError::InvalidSampleRate);
        }
        if self.block_size == 0 {
            return Err(RenderError::InvalidBlockSize);
        }
        self.duration_frames
            .checked_add(self.tail_frames)
            .ok_or(RenderError::FrameCountOverflow)
    }

    fn process_spec(self, input_channels: usize) -> Result<ProcessSpec, RenderError> {
        let _ = self.total_frames()?;
        Ok(ProcessSpec::new(
            self.sample_rate,
            self.block_size,
            input_channels,
            2,
        )?)
    }
}

/// A tempo and meter change at an absolute render frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MusicalTimeChange {
    /// Absolute frame at which this tempo and meter become active.
    pub absolute_frame: u64,
    /// Tempo in beats per minute.
    pub tempo_bpm: f64,
    /// Meter that becomes active at the change.
    pub time_signature: TimeSignature,
}

/// An ordered musical-time map used by the offline renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct MusicalTimeMap {
    changes: Vec<MusicalTimeChange>,
}

impl MusicalTimeMap {
    /// Create a musical-time map whose first change is active at frame zero.
    ///
    /// # Errors
    ///
    /// Returns an error when the map is empty, does not start at frame zero, is not strictly
    /// ordered, or contains a non-positive or non-finite tempo.
    pub fn new(changes: Vec<MusicalTimeChange>) -> Result<Self, RenderError> {
        let Some(first) = changes.first() else {
            return Err(RenderError::MusicalTimeMapEmpty);
        };
        if first.absolute_frame != 0 {
            return Err(RenderError::MusicalTimeMapMustStartAtZero);
        }
        if changes
            .iter()
            .any(|change| !change.tempo_bpm.is_finite() || change.tempo_bpm <= 0.0)
        {
            return Err(RenderError::InvalidTempo);
        }
        if changes
            .iter()
            .any(|change| !change.time_signature.is_valid())
        {
            return Err(RenderError::InvalidTimeSignature);
        }
        if changes
            .windows(2)
            .any(|window| window[0].absolute_frame >= window[1].absolute_frame)
        {
            return Err(RenderError::MusicalTimeMapNotSorted);
        }
        Ok(Self { changes })
    }

    /// Create a constant musical-time map.
    ///
    /// # Errors
    ///
    /// Returns an error when the tempo is non-positive or non-finite.
    pub fn constant(tempo_bpm: f64) -> Result<Self, RenderError> {
        Self::new(vec![MusicalTimeChange {
            absolute_frame: 0,
            tempo_bpm,
            time_signature: DEFAULT_TIME_SIGNATURE,
        }])
    }

    /// Return the musical-time changes in absolute-frame order.
    #[must_use]
    pub fn changes(&self) -> &[MusicalTimeChange] {
        &self.changes
    }

    #[cfg(test)]
    fn tempo_at(&self, absolute_frame: u64) -> f64 {
        let index = self
            .changes
            .partition_point(|change| change.absolute_frame <= absolute_frame)
            .saturating_sub(1);
        self.changes[index].tempo_bpm
    }

    #[cfg(test)]
    fn next_change_after(&self, absolute_frame: u64) -> Option<u64> {
        self.changes
            .iter()
            .find(|change| change.absolute_frame > absolute_frame)
            .map(|change| change.absolute_frame)
    }

    /// Prepare musical positions for one render sample rate.
    ///
    /// # Errors
    ///
    /// Returns an error when the sample rate is not finite and positive.
    pub fn prepare(&self, sample_rate: f64) -> Result<PreparedMusicalTimeMap, RenderError> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(RenderError::InvalidSampleRate);
        }
        let mut segments = Vec::with_capacity(self.changes.len());
        let mut beat_position = 0.0;
        let mut bar_position = 0.0;
        for (index, change) in self.changes.iter().enumerate() {
            if let Some(previous) = self.changes.get(index.saturating_sub(1)) {
                let frame_delta = change
                    .absolute_frame
                    .saturating_sub(previous.absolute_frame);
                #[allow(clippy::cast_precision_loss)]
                let frame_delta = frame_delta as f64;
                let beat_delta = frame_delta * previous.tempo_bpm / (60.0 * sample_rate);
                beat_position += beat_delta;
                if previous.time_signature == change.time_signature {
                    bar_position += beat_delta / previous.time_signature.beats_per_bar();
                } else {
                    bar_position = (bar_position
                        + beat_delta / previous.time_signature.beats_per_bar())
                    .ceil();
                }
            }
            segments.push(PreparedMusicalTimeSegment {
                start_frame: change.absolute_frame,
                tempo_bpm: change.tempo_bpm,
                time_signature: change.time_signature,
                beat_position,
                bar_position,
            });
        }
        Ok(PreparedMusicalTimeMap {
            sample_rate,
            segments,
        })
    }
}

/// Prepared musical-time positions for one sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedMusicalTimeMap {
    sample_rate: f64,
    segments: Vec<PreparedMusicalTimeSegment>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PreparedMusicalTimeSegment {
    start_frame: u64,
    tempo_bpm: f64,
    time_signature: TimeSignature,
    beat_position: f64,
    bar_position: f64,
}

impl PreparedMusicalTimeMap {
    fn segment_at(&self, absolute_frame: u64) -> PreparedMusicalTimeSegment {
        let index = self
            .segments
            .partition_point(|segment| segment.start_frame <= absolute_frame)
            .saturating_sub(1);
        self.segments[index]
    }

    /// Return the next musical-time change after an absolute frame.
    #[must_use]
    pub fn next_change_after(&self, absolute_frame: u64) -> Option<u64> {
        let index = self
            .segments
            .partition_point(|segment| segment.start_frame <= absolute_frame);
        self.segments.get(index).map(|segment| segment.start_frame)
    }

    /// Return the musical process context at an absolute frame.
    #[must_use]
    pub fn context_at(&self, absolute_frame: u64) -> ProcessContext {
        let segment = self.segment_at(absolute_frame);
        #[allow(clippy::cast_precision_loss)]
        let frame_delta = absolute_frame.saturating_sub(segment.start_frame) as f64;
        let beat_delta = frame_delta * segment.tempo_bpm / (60.0 * self.sample_rate);
        ProcessContext {
            absolute_frame,
            tempo_bpm: segment.tempo_bpm,
            beat_position: segment.beat_position + beat_delta,
            bar_position: segment.bar_position
                + beat_delta / segment.time_signature.beats_per_bar(),
            time_signature: segment.time_signature,
            transport_state: sonalloy_runtime::process::TransportState::Playing,
        }
    }
}

/// Audio produced by the Core renderer, without any file-format dependency.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedAudio {
    /// Integer sample rate suitable for a WAV header.
    pub sample_rate: u32,
    /// Channel-separated samples.
    pub channels: Vec<Vec<f32>>,
}

impl RenderedAudio {
    /// Number of frames in every channel.
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
}

/// Errors raised by the offline renderer.
#[derive(Debug, Error, PartialEq)]
pub enum RenderError {
    /// The sample rate is unsupported by the output contract.
    #[error("sample rate must be a positive integer representable by wav")]
    InvalidSampleRate,
    /// External audio was required but no input was provided.
    #[error("external audio input is required")]
    ExternalInputMissing,
    /// External audio was supplied to an instrument that does not use it.
    #[error("external audio input is not used by this instrument")]
    ExternalInputUnused,
    /// External audio does not use the compiled instrument sample rate.
    #[error("external audio sample rate does not match the render sample rate")]
    ExternalInputSampleRateMismatch,
    /// The process block size must be positive.
    #[error("block size must be greater than zero")]
    InvalidBlockSize,
    /// The output frame count cannot fit in memory or a process counter.
    #[error("render frame count overflow")]
    FrameCountOverflow,
    /// The render tempo is unsupported.
    #[error("tempo must be finite and greater than zero")]
    InvalidTempo,
    /// The time signature is unsupported.
    #[error("time signature is invalid")]
    InvalidTimeSignature,
    /// No musical-time change was supplied.
    #[error("musical time map must contain at least one change")]
    MusicalTimeMapEmpty,
    /// The first musical-time change must define the initial tempo and meter.
    #[error("musical time map must start at frame zero")]
    MusicalTimeMapMustStartAtZero,
    /// Musical-time changes must be strictly ordered by absolute frame.
    #[error("musical time map changes must be strictly ordered")]
    MusicalTimeMapNotSorted,
    /// The oscillator frequency is invalid.
    #[error("frequency must be finite and non-negative")]
    InvalidFrequency,
    /// The duration is invalid.
    #[error("duration must be finite and non-negative")]
    InvalidDuration,
    /// The runtime rejected a process block without a known render position.
    #[error("process failed: {0}")]
    Process(#[from] ProcessError),
    /// The runtime rejected a process block at the reported block start frame.
    #[error("process failed at frame {block_start_frame}: {error}")]
    ProcessAt {
        /// Runtime failure returned by the processor.
        error: ProcessError,
        /// Absolute frame at which the failed block began.
        block_start_frame: u64,
    },
    /// Scheduled events are not ordered by absolute frame.
    #[error("scheduled events must be ordered by absolute frame")]
    ScheduledEventsNotSorted,
    /// A scheduled event lies outside the requested render.
    #[error("scheduled event at frame {frame} is outside the render")]
    ScheduledEventOutOfRange {
        /// Invalid absolute frame.
        frame: u64,
    },
    /// A trace interval is zero.
    #[error("trace interval must be greater than zero")]
    TraceIntervalInvalid,
    /// A trace target is not present in the compiled parameter catalog.
    #[error("trace parameter handle {handle} is not present in the compiled catalog")]
    TraceParameterInvalid {
        /// Invalid dense parameter handle.
        handle: usize,
    },
    /// A trace would retain more observations than the diagnostic safety limit.
    #[error("trace would exceed the observation limit of {limit} records")]
    TraceLimitExceeded {
        /// Estimated or actual observation count.
        estimated: usize,
        /// Maximum allowed records.
        limit: usize,
    },
}

impl From<TraceError> for RenderError {
    fn from(error: TraceError) -> Self {
        match error {
            TraceError::TraceIntervalInvalid => Self::TraceIntervalInvalid,
            TraceError::TraceParameterInvalid { handle } => Self::TraceParameterInvalid { handle },
            TraceError::TraceLimitExceeded { estimated, limit } => {
                Self::TraceLimitExceeded { estimated, limit }
            }
            TraceError::ProcessAt {
                error,
                block_start_frame,
            } => Self::ProcessAt {
                error,
                block_start_frame,
            },
        }
    }
}

/// Convert seconds to an exact frame count using round-to-nearest.
///
/// # Errors
///
/// Returns an error when the duration or sample rate is invalid, or when the result cannot fit
/// in a frame counter.
pub fn seconds_to_frames(seconds: f64, sample_rate: f64) -> Result<u64, RenderError> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(RenderError::InvalidDuration);
    }
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(RenderError::InvalidSampleRate);
    }
    let frames = (seconds * sample_rate).round();
    if !frames.is_finite() || !(0.0..U64_LIMIT_AS_F64).contains(&frames) {
        return Err(RenderError::FrameCountOverflow);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frame_count = frames as u64;
    Ok(frame_count)
}

/// Render a sine oscillator through the Core Process Contract.
///
/// # Errors
///
/// Returns an error when the request is invalid or the runtime rejects a process block.
pub fn render_sine(
    frequency_hz: f32,
    request: RenderRequest,
) -> Result<RenderedAudio, RenderError> {
    if !frequency_hz.is_finite() || frequency_hz < 0.0 {
        return Err(RenderError::InvalidFrequency);
    }
    let mut runtime = SineRuntime::new(frequency_hz)?;
    render_processor(
        &mut runtime,
        request,
        &MusicalTimeMap::constant(DEFAULT_TEMPO_BPM)?,
    )
}

/// Render a compiled instrument from absolute-frame normalized events.
///
/// # Errors
///
/// Returns an error when the request, event timeline, or instrument runtime is invalid.
pub fn render_instrument(
    compiled: &Arc<CompiledInstrument>,
    request: RenderRequest,
    events: &[ScheduledEvent],
) -> Result<RenderedAudio, RenderError> {
    let musical_time_map = MusicalTimeMap::constant(DEFAULT_TEMPO_BPM)?;
    let render = OfflineRender {
        request,
        events,
        musical_time_map: &musical_time_map,
        external_audio: None,
    };
    Ok(render_offline(compiled, &render, &RenderObservation::default())?.audio)
}

/// Performance and inputs of one offline instrument render.
#[derive(Debug, Clone, Copy)]
pub struct OfflineRender<'a> {
    /// Output format and length.
    pub request: RenderRequest,
    /// Events ordered by absolute frame.
    pub events: &'a [ScheduledEvent],
    /// Tempo and meter over the render.
    pub musical_time_map: &'a MusicalTimeMap,
    /// Input signal, required exactly when the instrument uses external audio.
    pub external_audio: Option<&'a PreparedAudio>,
}

/// What to record besides the mixed audio.
#[derive(Debug, Clone, Default)]
pub struct RenderObservation {
    /// Runtime values to observe.
    pub trace: Option<TraceRequest>,
    /// Whether to record every enabled layer separately.
    pub layer_stems: bool,
}

/// Audio and recordings of one offline instrument render.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflineRenderOutput {
    /// Mixed output, delayed by [`CompiledInstrument::reported_latency_frames`].
    pub audio: RenderedAudio,
    /// Result of [`RenderObservation::trace`].
    pub trace: Option<TraceReport>,
    /// Enabled layers in Definition order; empty unless [`RenderObservation::layer_stems`] is set.
    pub layer_stems: Vec<LayerStem>,
}

/// Sound of one layer, summed over all voices before the voice and global processors.
///
/// Frame zero is the start of the performance and the length equals the mix without its latency.
/// The instrument's output gain and DC blocker are applied, so the stems of an instrument without
/// voice and global processors add up to its mix.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerStem {
    /// Layer identifier.
    pub layer_id: String,
    /// Stereo signal.
    pub audio: RenderedAudio,
}

/// Render a compiled instrument and record the requested observations.
///
/// Observations follow the same runtime that produces the audio. Trace frames count performance
/// time, which is ahead of the output by the instrument latency.
///
/// # Errors
///
/// Returns an error when the request, event timeline, external audio, or observation is invalid,
/// or when the runtime rejects a process block.
pub fn render_offline(
    compiled: &Arc<CompiledInstrument>,
    render: &OfflineRender<'_>,
    observation: &RenderObservation,
) -> Result<OfflineRenderOutput, RenderError> {
    let total_frames = validate_render_inputs(render.request, render.events)?;
    let performance_frames = total_frames.saturating_sub(compiled.reported_latency_frames);
    let mut trace = observation
        .trace
        .as_ref()
        .map(|request| {
            TraceCollector::new(request, compiled, performance_frames as u64, render.events)
        })
        .transpose()?;
    let mut runtime = prepare_instrument(compiled, render)?;
    if observation.layer_stems {
        runtime.capture_layer_stems(total_frames)?;
    }
    let audio = render_prepared(
        &mut runtime,
        compiled.required_input_channels(),
        render,
        trace
            .as_mut()
            .map(|trace| trace as &mut dyn RenderObserver<InstrumentRuntime>),
    )?;
    let alignment_frames = compiled.layer_alignment_latency_frames().min(total_frames);
    let layer_stems = runtime
        .take_layer_stems()
        .unwrap_or_default()
        .into_iter()
        .zip(&compiled.layers)
        .map(|(channels, layer)| LayerStem {
            layer_id: layer.id.clone(),
            audio: RenderedAudio {
                sample_rate: audio.sample_rate,
                channels: channels
                    .into_iter()
                    .map(|mut channel| {
                        channel.drain(..alignment_frames);
                        channel.truncate(performance_frames);
                        channel
                    })
                    .collect(),
            },
        })
        .collect();
    runtime.deactivate()?;
    Ok(OfflineRenderOutput {
        audio,
        trace: trace.map(TraceCollector::finish),
        layer_stems,
    })
}

/// Render an instrument, reset the same prepared runtime, and render the same events again.
///
/// This is intended for deterministic runtime diagnostics. Both renders use the same prepared
/// allocation and the second render begins only after [`InstrumentProcessor::reset`] succeeds.
///
/// # Errors
///
/// Returns an error when the request, event timeline, external audio, preparation, reset, or
/// either render is invalid.
pub fn render_offline_with_reset(
    compiled: &Arc<CompiledInstrument>,
    render: &OfflineRender<'_>,
) -> Result<(RenderedAudio, RenderedAudio), RenderError> {
    let input_channels = compiled.required_input_channels();
    let mut runtime = prepare_instrument(compiled, render)?;
    let first = render_prepared(&mut runtime, input_channels, render, None)?;
    runtime.reset()?;
    let second = render_prepared(&mut runtime, input_channels, render, None)?;
    runtime.deactivate()?;
    Ok((first, second))
}

fn prepare_instrument(
    compiled: &Arc<CompiledInstrument>,
    render: &OfflineRender<'_>,
) -> Result<InstrumentRuntime, RenderError> {
    validate_external_audio(compiled, render.request.sample_rate, render.external_audio)?;
    let spec = render
        .request
        .process_spec(compiled.required_input_channels())?;
    let mut runtime = InstrumentRuntime::new(Arc::clone(compiled));
    runtime.prepare(spec)?;
    runtime.activate()?;
    Ok(runtime)
}

/// Inspects a processor between process blocks.
trait RenderObserver<P> {
    /// Frames at which a block must end so that [`Self::observe`] can run, in ascending order.
    fn boundaries(&self) -> &[u64];

    fn observe(&mut self, processor: &P, context: ProcessContext) -> Result<(), RenderError>;
}

impl RenderObserver<InstrumentRuntime> for TraceCollector {
    fn boundaries(&self) -> &[u64] {
        self.boundaries()
    }

    fn observe(
        &mut self,
        processor: &InstrumentRuntime,
        context: ProcessContext,
    ) -> Result<(), RenderError> {
        TraceCollector::observe(self, processor, context).map_err(RenderError::from)
    }
}

/// Prepare a processor without audio input and render it.
fn render_processor<P: InstrumentProcessor>(
    processor: &mut P,
    request: RenderRequest,
    musical_time_map: &MusicalTimeMap,
) -> Result<RenderedAudio, RenderError> {
    processor.prepare(request.process_spec(0)?)?;
    processor.activate()?;
    let render = OfflineRender {
        request,
        events: &[],
        musical_time_map,
        external_audio: None,
    };
    let audio = render_prepared(processor, 0, &render, None)?;
    processor.deactivate()?;
    Ok(audio)
}

#[allow(clippy::too_many_lines)]
fn render_prepared<P: InstrumentProcessor>(
    processor: &mut P,
    input_channels: usize,
    render: &OfflineRender<'_>,
    mut observer: Option<&mut dyn RenderObserver<P>>,
) -> Result<RenderedAudio, RenderError> {
    let OfflineRender {
        request,
        events,
        musical_time_map,
        external_audio,
    } = *render;
    let total_frames_usize = validate_render_inputs(request, events)?;
    let timeline = musical_time_map.prepare(request.sample_rate)?;
    let mut observation_index = 0_usize;
    if let Some(observer) = observer.as_deref_mut()
        && observer.boundaries().first() == Some(&0)
    {
        observer.observe(processor, timeline.context_at(0))?;
        observation_index = 1;
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let sample_rate = request.sample_rate as u32;
    let mut audio = RenderedAudio {
        sample_rate,
        channels: vec![vec![0.0; total_frames_usize], vec![0.0; total_frames_usize]],
    };
    let mut offset = 0_usize;
    let mut event_index = 0_usize;
    let mut block_events = Vec::with_capacity(events.len());
    let mut input_left_scratch = vec![0.0_f32; request.block_size];
    let mut input_right_scratch = vec![0.0_f32; request.block_size];
    while offset < total_frames_usize {
        let next_observation = observer
            .as_deref()
            .and_then(|observer| observer.boundaries().get(observation_index).copied());
        let next_tempo_frame = timeline
            .next_change_after(u64::try_from(offset).map_err(|_| RenderError::FrameCountOverflow)?)
            .and_then(|frame| usize::try_from(frame).ok())
            .unwrap_or(total_frames_usize);
        let frames = (total_frames_usize - offset)
            .min(request.block_size)
            .min(next_tempo_frame.saturating_sub(offset))
            .min(
                next_observation.map_or(total_frames_usize - offset, |boundary| {
                    usize::try_from(boundary)
                        .ok()
                        .map_or(0, |boundary| boundary.saturating_sub(offset))
                }),
            );
        if frames == 0 {
            return Err(RenderError::FrameCountOverflow);
        }
        let end = offset + frames;
        block_events.clear();
        let end_frame = u64::try_from(end).map_err(|_| RenderError::FrameCountOverflow)?;
        while event_index < events.len() && events[event_index].absolute_frame < end_frame {
            let scheduled = events[event_index];
            if scheduled.absolute_frame < offset as u64 {
                return Err(RenderError::ScheduledEventsNotSorted);
            }
            block_events.push(ProcessEvent {
                sample_offset: usize::try_from(scheduled.absolute_frame - offset as u64)
                    .map_err(|_| RenderError::FrameCountOverflow)?,
                kind: scheduled.kind,
            });
            event_index += 1;
        }
        {
            for index in 0..frames {
                let source_frame = offset + index;
                let (left, right) = external_audio.map_or((0.0, 0.0), |audio| {
                    prepared_audio_stereo_sample(audio, source_frame)
                });
                match input_channels {
                    0 => {}
                    1 => input_left_scratch[index] = f32::midpoint(left, right),
                    2 => {
                        input_left_scratch[index] = left;
                        input_right_scratch[index] = right;
                    }
                    actual => {
                        return Err(RenderError::ProcessAt {
                            error: ProcessError::InvalidInputChannels { actual },
                            block_start_frame: u64::try_from(offset)
                                .map_err(|_| RenderError::FrameCountOverflow)?,
                        });
                    }
                }
            }
            let input_channels_storage: [&[f32]; 2] = [
                &input_left_scratch[..frames],
                &input_right_scratch[..frames],
            ];
            let input = &input_channels_storage[..input_channels];
            let (left_channel, right_channel) = audio.channels.split_at_mut(1);
            let mut output: [&mut [f32]; 2] = [
                &mut left_channel[0][offset..end],
                &mut right_channel[0][offset..end],
            ];
            let context = timeline
                .context_at(u64::try_from(offset).map_err(|_| RenderError::FrameCountOverflow)?);
            let block = ProcessBlock {
                frames,
                context,
                events: &block_events,
                input,
                output: &mut output,
            };
            let block_start_frame =
                u64::try_from(offset).map_err(|_| RenderError::FrameCountOverflow)?;
            processor
                .process(block)
                .map_err(|error| RenderError::ProcessAt {
                    error,
                    block_start_frame,
                })?;
        }
        offset = end;
        if let Some(observer) = observer.as_deref_mut()
            && next_observation == Some(end_frame)
        {
            observer.observe(processor, timeline.context_at(end_frame))?;
            observation_index += 1;
        }
    }
    Ok(audio)
}

fn validate_render_inputs(
    request: RenderRequest,
    events: &[ScheduledEvent],
) -> Result<usize, RenderError> {
    let total_frames = request.total_frames()?;
    let total_frames_usize =
        usize::try_from(total_frames).map_err(|_| RenderError::FrameCountOverflow)?;
    for window in events.windows(2) {
        if window[0].absolute_frame > window[1].absolute_frame {
            return Err(RenderError::ScheduledEventsNotSorted);
        }
    }
    if let Some(event) = events
        .iter()
        .find(|event| event.absolute_frame >= total_frames)
    {
        return Err(RenderError::ScheduledEventOutOfRange {
            frame: event.absolute_frame,
        });
    }
    Ok(total_frames_usize)
}

fn validate_external_audio(
    compiled: &CompiledInstrument,
    sample_rate: f64,
    external_audio: Option<&PreparedAudio>,
) -> Result<(), RenderError> {
    let required = compiled.required_input_channels();
    match (required, external_audio) {
        (0, None) => Ok(()),
        (0, Some(_)) => Err(RenderError::ExternalInputUnused),
        (_, None) => Err(RenderError::ExternalInputMissing),
        (_, Some(audio))
            if audio.sample_rate.total_cmp(&sample_rate) != std::cmp::Ordering::Equal =>
        {
            Err(RenderError::ExternalInputSampleRateMismatch)
        }
        (_, Some(audio)) if !matches!(audio.channel_count(), 1 | 2) => {
            Err(RenderError::ProcessAt {
                error: ProcessError::InvalidInputChannels {
                    actual: audio.channel_count(),
                },
                block_start_frame: 0,
            })
        }
        (_, Some(_)) => Ok(()),
    }
}

fn prepared_audio_stereo_sample(audio: &PreparedAudio, frame: usize) -> (f32, f32) {
    match &audio.channels {
        PreparedAudioChannels::Mono { samples } => {
            let sample = samples.get(frame).copied().unwrap_or(0.0);
            (sample, sample)
        }
        PreparedAudioChannels::Stereo { left, right } => (
            left.get(frame).copied().unwrap_or(0.0),
            right.get(frame).copied().unwrap_or(0.0),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InstrumentProcessor, MusicalTimeChange, MusicalTimeMap, ProcessBlock, ProcessError,
        ProcessSpec, RenderError, RenderRequest, render_processor, render_sine, seconds_to_frames,
    };
    use crate::diagnostics::from_render_error;
    use sonalloy_runtime::process::{DEFAULT_TIME_SIGNATURE, TimeSignature};
    use sonalloy_schema::diagnostics::{DiagnosticCode, DiagnosticSeverity};

    struct FailingProcessor {
        calls: usize,
    }

    struct TempoRecordingProcessor {
        blocks: Vec<(u64, usize, f64)>,
    }

    impl InstrumentProcessor for FailingProcessor {
        fn prepare(&mut self, _spec: ProcessSpec) -> Result<(), ProcessError> {
            Ok(())
        }

        fn activate(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }

        fn process(&mut self, _block: ProcessBlock<'_>) -> Result<(), ProcessError> {
            self.calls += 1;
            if self.calls == 2 {
                Err(ProcessError::EventsUnsupported)
            } else {
                Ok(())
            }
        }

        fn reset(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }

        fn deactivate(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }
    }

    impl InstrumentProcessor for TempoRecordingProcessor {
        fn prepare(&mut self, _spec: ProcessSpec) -> Result<(), ProcessError> {
            Ok(())
        }

        fn activate(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }

        fn process(&mut self, block: ProcessBlock<'_>) -> Result<(), ProcessError> {
            self.blocks.push((
                block.context.absolute_frame,
                block.frames,
                block.context.tempo_bpm,
            ));
            Ok(())
        }

        fn reset(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }

        fn deactivate(&mut self) -> Result<(), ProcessError> {
            Ok(())
        }
    }

    fn request(duration_frames: u64, tail_frames: u64, block_size: usize) -> RenderRequest {
        RenderRequest {
            sample_rate: 48_000.0,
            block_size,
            duration_frames,
            tail_frames,
        }
    }

    #[test]
    fn one_frame_and_tail_are_rendered_exactly() {
        let audio = render_sine(440.0, request(1, 3, 2)).expect("short render");
        assert_eq!(audio.frames(), 4);
        assert!(
            audio
                .channels
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
    }

    #[test]
    fn final_non_aligned_block_does_not_add_frames() {
        let audio = render_sine(440.0, request(17, 0, 5)).expect("non-aligned render");
        assert_eq!(audio.frames(), 17);
    }

    #[test]
    fn process_error_during_render_is_returned() {
        let mut processor = FailingProcessor { calls: 0 };
        let musical_time_map = MusicalTimeMap::constant(120.0).expect("tempo map");
        let error = render_processor(&mut processor, request(17, 0, 5), &musical_time_map)
            .expect_err("second process call should fail");
        assert_eq!(
            error,
            RenderError::ProcessAt {
                error: ProcessError::EventsUnsupported,
                block_start_frame: 5,
            }
        );
        assert_eq!(processor.calls, 2);
    }

    #[test]
    fn tempo_boundaries_split_process_contexts() {
        let musical_time_map = MusicalTimeMap::new(vec![
            MusicalTimeChange {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            },
            MusicalTimeChange {
                absolute_frame: 32,
                tempo_bpm: 90.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            },
            MusicalTimeChange {
                absolute_frame: 80,
                tempo_bpm: 60.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            },
        ])
        .expect("tempo map");
        let mut processor = TempoRecordingProcessor { blocks: Vec::new() };

        render_processor(&mut processor, request(96, 0, 64), &musical_time_map)
            .expect("tempo-aware render");

        assert_eq!(processor.blocks.len(), 3);
        assert_eq!((processor.blocks[0].0, processor.blocks[0].1), (0, 32));
        assert_eq!((processor.blocks[1].0, processor.blocks[1].1), (32, 48));
        assert_eq!((processor.blocks[2].0, processor.blocks[2].1), (80, 16));
        assert!((processor.blocks[0].2 - 120.0).abs() < f64::EPSILON);
        assert!((processor.blocks[1].2 - 90.0).abs() < f64::EPSILON);
        assert!((processor.blocks[2].2 - 60.0).abs() < f64::EPSILON);
    }

    #[test]
    fn duration_conversion_uses_round_to_nearest() {
        assert_eq!(seconds_to_frames(1.0, 48_000.0), Ok(48_000));
        assert_eq!(seconds_to_frames(0.5 / 48_000.0, 48_000.0), Ok(1));
        assert_eq!(
            seconds_to_frames(-1.0, 48_000.0),
            Err(RenderError::InvalidDuration)
        );
    }

    #[test]
    fn invalid_request_becomes_an_error_diagnostic() {
        let error = render_sine(440.0, request(1, 0, 0)).expect_err("invalid block size");
        let diagnostic = from_render_error(&error);
        assert_eq!(diagnostic.code, DiagnosticCode::RenderError);
        assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    }

    #[test]
    fn musical_time_map_requires_valid_ordered_changes() {
        assert_eq!(
            MusicalTimeMap::new(Vec::new()),
            Err(RenderError::MusicalTimeMapEmpty)
        );
        assert_eq!(
            MusicalTimeMap::new(vec![MusicalTimeChange {
                absolute_frame: 1,
                tempo_bpm: 120.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            }]),
            Err(RenderError::MusicalTimeMapMustStartAtZero)
        );
        assert_eq!(
            MusicalTimeMap::new(vec![
                MusicalTimeChange {
                    absolute_frame: 0,
                    tempo_bpm: 120.0,
                    time_signature: DEFAULT_TIME_SIGNATURE,
                },
                MusicalTimeChange {
                    absolute_frame: 0,
                    tempo_bpm: 90.0,
                    time_signature: DEFAULT_TIME_SIGNATURE,
                },
            ]),
            Err(RenderError::MusicalTimeMapNotSorted)
        );
        assert_eq!(
            MusicalTimeMap::constant(f64::NAN),
            Err(RenderError::InvalidTempo)
        );
    }

    #[test]
    fn musical_time_map_exposes_the_tempo_at_each_boundary() {
        let map = MusicalTimeMap::new(vec![
            MusicalTimeChange {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            },
            MusicalTimeChange {
                absolute_frame: 32,
                tempo_bpm: 90.0,
                time_signature: DEFAULT_TIME_SIGNATURE,
            },
        ])
        .expect("tempo map");
        assert_eq!(map.changes().len(), 2);
        assert!((map.tempo_at(0) - 120.0).abs() < f64::EPSILON);
        assert!((map.tempo_at(31) - 120.0).abs() < f64::EPSILON);
        assert!((map.tempo_at(32) - 90.0).abs() < f64::EPSILON);
        assert_eq!(map.next_change_after(0), Some(32));
        assert_eq!(map.next_change_after(32), None);
    }

    #[test]
    fn prepared_musical_time_tracks_beats_and_resets_bars_on_meter_change() {
        let map = MusicalTimeMap::new(vec![
            MusicalTimeChange {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                time_signature: TimeSignature {
                    numerator: 4,
                    denominator: 4,
                },
            },
            MusicalTimeChange {
                absolute_frame: 48_000,
                tempo_bpm: 120.0,
                time_signature: TimeSignature {
                    numerator: 3,
                    denominator: 4,
                },
            },
        ])
        .expect("valid musical-time map");
        let prepared = map.prepare(48_000.0).expect("prepared map");

        let before_change = prepared.context_at(47_999);
        let at_change = prepared.context_at(48_000);
        let later = prepared.context_at(72_000);

        assert!((before_change.beat_position - 1.999_958_333_333_333_3).abs() < 1e-12);
        assert!((at_change.beat_position - 2.0).abs() < f64::EPSILON);
        assert!((at_change.bar_position - 1.0).abs() < f64::EPSILON);
        assert_eq!(at_change.time_signature.denominator, 4);
        assert!((later.beat_position - 3.0).abs() < f64::EPSILON);
        assert!((later.bar_position - (4.0 / 3.0)).abs() < 1e-12);
    }

    #[test]
    fn musical_time_map_rejects_invalid_meter() {
        assert_eq!(
            MusicalTimeMap::new(vec![MusicalTimeChange {
                absolute_frame: 0,
                tempo_bpm: 120.0,
                time_signature: TimeSignature {
                    numerator: 4,
                    denominator: 3,
                },
            }]),
            Err(RenderError::InvalidTimeSignature)
        );
    }
}
