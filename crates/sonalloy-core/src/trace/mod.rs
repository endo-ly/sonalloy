//! Observation of runtime values during an offline render.

mod breakdown;
mod series;
mod signal;

use crate::compiler::CompiledInstrument;
use crate::parameter::ParameterHandle;
use crate::process::{ProcessContext, ScheduledEvent};
use crate::render::RenderError;
use crate::runtime::InstrumentRuntime;

use breakdown::BreakdownCollector;
pub use breakdown::{
    MAX_TRACE_OBSERVATIONS, RenderTraceReport, TraceContribution, TraceDepth, TraceObservation,
    TraceParameterReport, TraceRoute, TraceVoice, TraceVoiceState,
};
use series::SeriesCollector;
pub use series::{MAX_TRACE_SERIES_VALUES, SeriesVoice, SignalSeries, TraceSeries};
pub(crate) use signal::TraceSignalKind;
pub use signal::{TraceScope, TraceSignal, TraceSignalDescriptor, TraceSignalError};

/// Request to observe runtime values during an offline render.
#[derive(Debug, Clone)]
pub struct TraceRequest {
    /// Values to observe and how much detail to keep.
    pub targets: TraceTargets,
    /// Period between regular observations in frames, counted from `start_frame`.
    pub every_frames: usize,
    /// First observed frame of the render. Reported frames are relative to it.
    pub start_frame: u64,
}

/// Values observed by a trace.
#[derive(Debug, Clone)]
pub enum TraceTargets {
    /// Parameters with their base value, route contributions, and clamping.
    Breakdown(Vec<ParameterHandle>),
    /// Final values only, in a columnar form that fits whole performances.
    Series(Vec<TraceSignal>),
}

/// Observations collected for one [`TraceRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum TraceReport {
    /// Result of [`TraceTargets::Breakdown`].
    Breakdown(RenderTraceReport),
    /// Result of [`TraceTargets::Series`].
    Series(TraceSeries),
}

enum Collector {
    Breakdown(BreakdownCollector),
    Series(SeriesCollector),
}

/// Observes a runtime at the frames selected by one trace request.
pub(crate) struct TraceCollector {
    collector: Collector,
    start_frame: u64,
    boundaries: Vec<u64>,
}

impl TraceCollector {
    /// Resolve the observation frames within the first `trace_frames` frames of a render.
    pub(crate) fn new(
        request: &TraceRequest,
        compiled: &CompiledInstrument,
        trace_frames: u64,
        events: &[ScheduledEvent],
    ) -> Result<Self, RenderError> {
        if request.every_frames == 0 {
            return Err(RenderError::TraceIntervalInvalid);
        }
        let start_frame = request.start_frame;
        let boundary_count =
            boundary_count(start_frame..trace_frames, request.every_frames, events);
        let collector = match &request.targets {
            TraceTargets::Breakdown(handles) => {
                let collector =
                    BreakdownCollector::new(handles.clone(), request.every_frames, compiled)?;
                collector.check_capacity(boundary_count, compiled.performance.voice_count)?;
                Collector::Breakdown(collector)
            }
            TraceTargets::Series(signals) => {
                series::check_limit(boundary_count)?;
                Collector::Series(SeriesCollector::new(
                    signals,
                    request.every_frames,
                    start_frame,
                    compiled,
                ))
            }
        };
        let mut boundaries = Vec::with_capacity(boundary_count);
        if start_frame < trace_frames {
            boundaries.extend((start_frame..trace_frames).step_by(request.every_frames));
            boundaries.extend(event_boundaries(start_frame..trace_frames, events));
            boundaries.push(trace_frames);
            boundaries.sort_unstable();
            boundaries.dedup();
        }
        Ok(Self {
            collector,
            start_frame,
            boundaries,
        })
    }

    /// Return the observation frames in ascending order.
    pub(crate) fn boundaries(&self) -> &[u64] {
        &self.boundaries
    }

    pub(crate) fn observe(
        &mut self,
        runtime: &InstrumentRuntime,
        context: ProcessContext,
    ) -> Result<(), RenderError> {
        let frame = context.absolute_frame - self.start_frame;
        match &mut self.collector {
            Collector::Breakdown(collector) => collector.observe(runtime, frame, context),
            Collector::Series(collector) => collector.observe(runtime, frame, context),
        }
    }

    pub(crate) fn finish(self) -> TraceReport {
        match self.collector {
            Collector::Breakdown(collector) => TraceReport::Breakdown(collector.finish()),
            Collector::Series(collector) => TraceReport::Series(collector.finish()),
        }
    }
}

/// Frames immediately after each event inside `range`.
fn event_boundaries(
    range: std::ops::Range<u64>,
    events: &[ScheduledEvent],
) -> impl Iterator<Item = u64> {
    events
        .iter()
        .map(|event| event.absolute_frame)
        .filter(move |frame| range.contains(frame))
        .map(|frame| frame + 1)
}

/// Upper bound of the observation frames, computed before they are allocated.
fn boundary_count(
    range: std::ops::Range<u64>,
    every_frames: usize,
    events: &[ScheduledEvent],
) -> usize {
    if range.is_empty() {
        return 0;
    }
    let periodic = (range.end - range.start).div_ceil(every_frames as u64);
    usize::try_from(periodic)
        .unwrap_or(usize::MAX)
        .saturating_add(event_boundaries(range, events).count())
        .saturating_add(1)
}
