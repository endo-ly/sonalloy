use sonalloy_schema::definition::{
    LfoPhaseMode, LfoWaveform, ModulationCurve, ModulationDurationUnit, ModulationRateUnit,
};
use sonalloy_schema::parameter::ParameterHandle;

use super::generator::CompiledAdsr;

/// Dense source handle for voice-scoped sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceHandle(usize);

impl SourceHandle {
    /// Construct a handle from its dense source index.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Return the dense source index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Dense handle for an instrument-scoped source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstrumentSourceHandle(usize);

impl InstrumentSourceHandle {
    /// Construct a handle from its dense source index.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Return the dense source index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Compiled voice source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledSource {
    /// Stable source identifier.
    pub id: String,
    /// Compiled source behavior.
    pub source: CompiledVoiceSource,
}

/// Compiled voice source behavior.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledVoiceSource {
    /// Built-in note velocity source.
    Velocity,
    /// Built-in key tracking source.
    KeyTracking,
    /// Periodic low-frequency oscillator.
    Lfo(CompiledLfo),
    /// Note lifecycle envelope.
    Envelope(CompiledModEnvelope),
    /// Note-scoped deterministic random value.
    Random(CompiledRandom),
    /// Multi-segment envelope.
    Mseg(CompiledMseg),
    /// Held step sequence.
    Step(CompiledStep),
    /// Deterministic sample-and-hold source.
    SampleHold(CompiledSampleHold),
    /// Deterministic smooth-random source.
    SmoothRandom(CompiledSmoothRandom),
}

/// Compiled LFO settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledLfo {
    /// LFO waveform.
    pub waveform: LfoWaveform,
    /// Rate value.
    pub rate: f32,
    /// Rate unit.
    pub rate_unit: ModulationRateUnit,
    /// Initial phase.
    pub phase: f32,
    /// Phase behavior at Note On.
    pub phase_mode: LfoPhaseMode,
    /// FNV-1a hash of the stable source identifier.
    pub source_hash: u64,
}

/// Compiled modulation envelope settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledModEnvelope {
    /// Sample-rate-specific envelope.
    pub envelope: CompiledAdsr,
}

/// Compiled deterministic random settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledRandom {
    /// Explicit source seed.
    pub seed: u64,
    /// FNV-1a hash of the stable source identifier, precomputed off the audio path.
    pub source_hash: u64,
}

/// Compiled MSEG segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledMsegSegment {
    /// Duration value.
    pub duration: f32,
    /// Duration unit.
    pub duration_unit: ModulationDurationUnit,
    /// Segment target.
    pub target: f32,
    /// Segment interpolation curve.
    pub curve: sonalloy_schema::definition::ModulationSegmentCurve,
}

/// Compiled MSEG source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledMseg {
    /// Initial value.
    pub initial_value: f32,
    /// Compiled segments.
    pub segments: Box<[CompiledMsegSegment]>,
    /// Optional loop range.
    pub loop_range: Option<(usize, usize)>,
}

/// Compiled step source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledStep {
    /// Held values.
    pub values: Box<[f32]>,
    /// Step rate.
    pub rate: f32,
    /// Rate unit.
    pub rate_unit: ModulationRateUnit,
    /// Slew time applied to each step transition in seconds.
    pub slew_seconds: f32,
}

/// Compiled sample-and-hold source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledSampleHold {
    /// Explicit seed.
    pub seed: u64,
    /// Source identifier hash.
    pub source_hash: u64,
    /// Update rate.
    pub rate: f32,
    /// Rate unit.
    pub rate_unit: ModulationRateUnit,
    /// Slew time applied to each held transition in seconds.
    pub slew_seconds: f32,
}

/// Compiled smooth-random source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledSmoothRandom {
    /// Explicit seed.
    pub seed: u64,
    /// Source identifier hash.
    pub source_hash: u64,
    /// Transition rate.
    pub rate: f32,
    /// Rate unit.
    pub rate_unit: ModulationRateUnit,
}

/// Compiled instrument-scoped source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledInstrumentSource {
    /// Stable source identifier.
    pub id: String,
    /// Compiled source behavior.
    pub source: CompiledInstrumentSourceKind,
}

/// Compiled instrument-scoped source behavior.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompiledInstrumentSourceKind {
    /// Shared pitch bend.
    PitchBend,
    /// Shared modulation wheel.
    ModWheel,
    /// Shared channel aftertouch.
    Aftertouch,
    /// Macro parameter source.
    Macro { parameter: ParameterHandle },
    /// Transport beat phase.
    BeatPhase,
    /// Transport bar phase.
    BarPhase,
    /// Shared external amplitude envelope.
    EnvelopeFollower(CompiledEnvelopeFollower),
}

/// Sample-rate-specific envelope follower settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledEnvelopeFollower {
    /// Attack coefficient.
    pub attack_coeff: f32,
    /// Release coefficient.
    pub release_coeff: f32,
    /// Input gain in linear amplitude.
    pub input_gain_linear: f32,
}

/// A source reference in a compiled route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledSourceRef {
    /// Voice-scoped source table entry.
    Voice(SourceHandle),
    /// Instrument-scoped source table entry.
    Instrument(InstrumentSourceHandle),
}

/// Compiled layer-vector binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledVector {
    /// Two-way crossfade.
    TwoWay {
        /// Position parameter.
        position: ParameterHandle,
        /// Bound layer indices.
        layers: [usize; 2],
    },
    /// Four-way XY mixer.
    FourWay {
        /// Horizontal axis parameter.
        x: ParameterHandle,
        /// Vertical axis parameter.
        y: ParameterHandle,
        /// Bound layer indices in top-left, top-right, bottom-left, bottom-right order.
        layers: [usize; 4],
    },
}

/// Compiled route with a fixed target and source evaluation order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledRoute {
    /// Compiled source reference.
    pub source: CompiledSourceRef,
    /// Target parameter handle.
    pub target: ParameterHandle,
    /// Signed depth in the target descriptor's modulation domain.
    pub depth: f32,
    /// Source curve.
    pub curve: ModulationCurve,
    /// Optional instrument-scoped depth multiplier.
    pub depth_control: Option<InstrumentSourceHandle>,
}

/// Contiguous route range for one target handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteRange {
    /// First route index.
    pub start: usize,
    /// Number of routes.
    pub len: usize,
}
