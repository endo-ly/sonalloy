use std::sync::Arc;

use sonalloy_core::{
    CompiledInstrument, MusicalTimeMap, OfflineRender, ParameterHandle, RenderError,
    RenderObservation, RenderRequest, RenderTraceReport, RenderedAudio, ScheduledEvent,
    TraceReport, TraceRequest, TraceTargets, render_offline,
};

/// Render at 120 BPM while tracing the routes of the given parameters.
pub(crate) fn render_breakdown(
    compiled: &Arc<CompiledInstrument>,
    request: RenderRequest,
    events: &[ScheduledEvent],
    parameters: Vec<ParameterHandle>,
    every_frames: usize,
) -> Result<(RenderedAudio, RenderTraceReport), RenderError> {
    let output = render_offline(
        compiled,
        &OfflineRender {
            request,
            events,
            musical_time_map: &MusicalTimeMap::constant(120.0).expect("tempo map"),
            external_audio: None,
        },
        &RenderObservation {
            trace: Some(TraceRequest {
                targets: TraceTargets::Breakdown(parameters),
                every_frames,
                start_frame: 0,
            }),
            layer_stems: false,
        },
    )?;
    let Some(TraceReport::Breakdown(report)) = output.trace else {
        panic!("a breakdown was requested");
    };
    Ok((output.audio, report))
}
