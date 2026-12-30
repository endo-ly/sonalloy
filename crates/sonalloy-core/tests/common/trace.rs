use std::sync::Arc;

use sonalloy_core::{
    MusicalTimeMap, OfflineRender, RenderError, RenderObservation, RenderRequest, RenderedAudio,
    render_offline,
};
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_runtime::process::ScheduledEvent;
use sonalloy_runtime::trace::{RenderTraceReport, TraceReport, TraceRequest, TraceTargets};
use sonalloy_schema::parameter::ParameterHandle;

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
