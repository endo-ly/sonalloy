use serde::Serialize;

use crate::compiler::CompiledInstrument;
use crate::parameter::{ModulationUnit, ParameterHandle, ParameterUnit};
use crate::process::ProcessContext;
use crate::render::RenderError;
use crate::runtime::InstrumentRuntime;

/// Maximum number of observations retained by one route-level trace.
pub const MAX_TRACE_OBSERVATIONS: usize = 100_000;

/// Route-level trace report grouped by selected parameter.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderTraceReport {
    /// Regular observation period.
    pub every_frames: usize,
    /// Reports in the order requested by the caller.
    pub parameters: Vec<TraceParameterReport>,
}

/// Trace observations for one selected parameter.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceParameterReport {
    /// Canonical parameter identifier.
    pub parameter: String,
    /// Native target unit.
    pub unit: ParameterUnit,
    /// Observations in timeline and voice order.
    pub observations: Vec<TraceObservation>,
}

/// One runtime parameter observation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceObservation {
    /// Public frame after which the state was sampled.
    pub frame: u64,
    /// Public time in seconds.
    pub seconds: f64,
    /// Canonical parameter identifier.
    pub parameter: String,
    /// Native target unit.
    pub unit: ParameterUnit,
    /// Voice identity, or null for a global target.
    pub voice: Option<TraceVoice>,
    /// Native base value before route evaluation.
    pub base: f32,
    /// Route details in Definition order.
    pub routes: Vec<TraceRoute>,
    /// Native value before the target clamp.
    pub before_clamp: f32,
    /// Native value after the target clamp.
    #[serde(rename = "final")]
    pub final_value: f32,
    /// Whether the target clamp changed the value.
    pub clamped: bool,
    /// Runtime pitch glide offset added after Layer Tuning route evaluation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portamento_offset_cents: Option<f32>,
    /// Native value after adding the Portamento offset, when Portamento is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_value: Option<f32>,
}

/// Identity and state of a voice at one trace point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TraceVoice {
    /// Prepared voice index.
    pub index: usize,
    /// Frontend note identity.
    pub note_id: u64,
    /// MIDI note number.
    pub note_number: u8,
    /// MIDI velocity.
    pub velocity: u8,
    /// Current voice lifecycle state.
    pub state: TraceVoiceState,
}

/// Public voice lifecycle state used by Trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceVoiceState {
    /// Note is held or sustaining.
    Active,
    /// Note Off has started release.
    Releasing,
    /// Voice is fading out after being stolen or choked.
    FadingOut,
}

/// One route's source and direct-depth contribution.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceRoute {
    /// Source identifier.
    pub source: String,
    /// Raw source value before curve shaping.
    pub raw: f32,
    /// Source value after curve shaping.
    pub shaped: f32,
    /// Definition-level depth.
    pub depth: TraceDepth,
    /// Contribution in the target modulation domain.
    pub contribution: TraceContribution,
}

/// Definition-level depth included in a trace record.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TraceDepth {
    /// Signed depth.
    pub value: f32,
    /// Depth unit.
    pub unit: ModulationUnit,
}

/// One route's signed domain delta and logarithmic factor when applicable.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TraceContribution {
    /// Signed domain delta.
    pub value: f32,
    /// Domain unit.
    pub unit: ModulationUnit,
    /// Multiplicative factor for Log2 targets.
    pub factor: Option<f32>,
}

/// Collects route-level observations of selected parameters.
pub(super) struct BreakdownCollector {
    handles: Vec<ParameterHandle>,
    observation_count: usize,
    report: RenderTraceReport,
}

impl BreakdownCollector {
    pub(super) fn new(
        handles: Vec<ParameterHandle>,
        every_frames: usize,
        compiled: &CompiledInstrument,
    ) -> Result<Self, RenderError> {
        let parameters = handles
            .iter()
            .map(|handle| {
                let descriptor = compiled.parameter_descriptor(*handle).ok_or(
                    RenderError::TraceParameterInvalid {
                        handle: handle.index(),
                    },
                )?;
                Ok(TraceParameterReport {
                    parameter: descriptor.id.clone(),
                    unit: descriptor.unit,
                    observations: Vec::new(),
                })
            })
            .collect::<Result<_, RenderError>>()?;
        Ok(Self {
            handles,
            observation_count: 0,
            report: RenderTraceReport {
                every_frames,
                parameters,
            },
        })
    }

    /// Reject a trace whose worst case cannot fit, before any audio is rendered.
    pub(super) fn check_capacity(
        &self,
        boundary_count: usize,
        voice_count: usize,
    ) -> Result<(), RenderError> {
        check_limit(
            boundary_count
                .saturating_mul(self.handles.len())
                .saturating_mul(voice_count.max(1)),
        )
    }

    pub(super) fn observe(
        &mut self,
        runtime: &InstrumentRuntime,
        frame: u64,
        context: ProcessContext,
    ) -> Result<(), RenderError> {
        for (handle, parameter) in self.handles.iter().zip(&mut self.report.parameters) {
            let retained = parameter.observations.len();
            runtime
                .trace_parameter(*handle, frame, context, &mut parameter.observations)
                .map_err(|error| RenderError::ProcessAt {
                    error,
                    block_start_frame: context.absolute_frame,
                })?;
            self.observation_count += parameter.observations.len() - retained;
        }
        check_limit(self.observation_count)
    }

    pub(super) fn finish(self) -> RenderTraceReport {
        self.report
    }
}

fn check_limit(observations: usize) -> Result<(), RenderError> {
    if observations > MAX_TRACE_OBSERVATIONS {
        return Err(RenderError::TraceLimitExceeded {
            estimated: observations,
            limit: MAX_TRACE_OBSERVATIONS,
        });
    }
    Ok(())
}
