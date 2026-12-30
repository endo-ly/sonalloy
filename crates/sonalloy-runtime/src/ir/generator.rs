use std::sync::Arc;

use sonalloy_schema::definition::{
    AdsrCurve, GranularWindow, NoiseColor, NonlinearScopeDefinition, OperatorAlgorithm,
    OperatorModulationMode, OscillatorWaveform, OversamplingModeDefinition, PhaseMode,
    SampleNormalizationDefinition, SampleNoteOffBehavior, SampleStretchOptions,
    SampleStretchPreset, WaveSequenceDirection, WavetableFramePhaseMode,
};
use sonalloy_schema::parameter::ParameterHandle;

use crate::audio::{PreparedAudioChannels, PreparedAudioSource};

use super::spectral::{PreparedSpectralAsset, SpectralSynthesisPlan};
use super::{BASIC_FREQUENCY_LIMIT_RATIO, effective_max_frequency};

pub const GRANULAR_GRAIN_POOL_LIMIT: usize = 64;
pub const PHASE_DOMAIN_FREQUENCY_LIMIT_RATIO: f64 = 0.24;

/// Build the shared sine lookup table used by partial-bank generators.
#[must_use]
pub fn build_sine_table() -> Arc<[f32]> {
    const SINE_TABLE_LENGTH: usize = 4096;
    let mut table = Vec::with_capacity(SINE_TABLE_LENGTH + 1);
    #[allow(clippy::cast_precision_loss)]
    for index in 0..=SINE_TABLE_LENGTH {
        let phase = index as f32 / SINE_TABLE_LENGTH as f32;
        table.push((std::f32::consts::TAU * phase).sin());
    }
    Arc::from(table.into_boxed_slice())
}

/// Compiled generator variants.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum CompiledGenerator {
    /// Oscillator generator.
    Oscillator(CompiledOscillator),
    /// Noise generator.
    Noise(CompiledNoise),
    /// Fractional-delay feedback string generator.
    PhysicalString(CompiledPhysicalString),
    /// Native modal resonator generator.
    Modal(CompiledModal),
    /// Directly specified sine partial generator.
    Additive(CompiledAdditive),
    /// Harmonic generator shaped by interpolated formant profiles.
    Formant(CompiledFormant),
    /// Prepared sample generator.
    Sample(CompiledSample),
    /// Prepared granular generator.
    Granular(CompiledGranular),
    /// Prepared Wave Sequence generator.
    WaveSequence(CompiledWaveSequence),
    /// Prepared band-limited wavetable generator.
    Wavetable(CompiledWavetable),
    /// Prepared spectral resynthesis generator.
    Spectral(CompiledSpectral),
    /// Fixed-topology four-operator modulation generator.
    OperatorModulation(CompiledOperatorModulation),
}

/// Fixed channel layout produced by a compiled generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorOutputMode {
    /// A single source channel is passed through the mono layer path.
    Mono,
    /// Independent left and right source channels are passed through the stereo layer path.
    Stereo,
}

impl CompiledGenerator {
    /// Return the fixed channel layout for this generator.
    #[must_use]
    pub fn output_mode(&self) -> GeneratorOutputMode {
        match self {
            Self::Oscillator(value) => value.unison.output_mode(),
            Self::Noise(_) | Self::Granular(_) | Self::PhysicalString(_) | Self::Modal(_) => {
                GeneratorOutputMode::Stereo
            }
            Self::Additive(_) | Self::Formant(_) => GeneratorOutputMode::Mono,
            Self::WaveSequence(value) => value.output_mode(),
            Self::Sample(value) => value.output_mode(),
            Self::Wavetable(value) => value.unison.output_mode(),
            Self::Spectral(value) => value.output_mode(),
            Self::OperatorModulation(value) => value.unison.output_mode(),
        }
    }

    /// Return the maximum latency prepared for this generator.
    #[must_use]
    pub fn max_intrinsic_latency_frames(&self) -> usize {
        match self {
            Self::Sample(value) => value
                .stretch_latency
                .map_or(0, CompiledStretchLatency::max_output_frames),
            Self::Spectral(value) => value.latency_frames,
            Self::Oscillator(_)
            | Self::Noise(_)
            | Self::Additive(_)
            | Self::Formant(_)
            | Self::Granular(_)
            | Self::WaveSequence(_)
            | Self::Wavetable(_)
            | Self::PhysicalString(_)
            | Self::Modal(_)
            | Self::OperatorModulation(_) => 0,
        }
    }

    /// Return whether the generator has the prepared data needed to sound.
    #[must_use]
    pub(crate) fn is_available(&self) -> bool {
        match self {
            Self::Oscillator(_)
            | Self::Noise(_)
            | Self::Additive(_)
            | Self::Formant(_)
            | Self::PhysicalString(_)
            | Self::Modal(_)
            | Self::OperatorModulation(_) => true,
            Self::Granular(value) => value.source.is_some(),
            Self::WaveSequence(value) => value.steps.iter().any(|step| step.source.is_some()),
            Self::Sample(value) => value.zones.iter().any(CompiledSampleZone::is_enabled),
            Self::Wavetable(value) => value.prepared.is_some(),
            Self::Spectral(value) => {
                value.source.is_some() && (value.asset_b_path.is_none() || value.source_b.is_some())
            }
        }
    }
}

/// Generator parameter handles owned by an oscillator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledOscillatorParameters {
    /// Pulse width handle for a pulse waveform.
    pub pulse_width: Option<ParameterHandle>,
    /// Waveshaping amount handle.
    pub waveshape: Option<ParameterHandle>,
    /// Phase-distortion amount handle.
    pub phase_distortion: Option<ParameterHandle>,
    /// Wavefolder amount handle.
    pub wavefold: Option<ParameterHandle>,
    /// Oscillator feedback amount handle.
    pub oscillator_feedback: Option<ParameterHandle>,
    /// Unison detune handle.
    pub unison_detune: Option<ParameterHandle>,
    /// Unison stereo spread handle.
    pub unison_spread: Option<ParameterHandle>,
}

/// Backend selected for a compiled oscillator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledOscillatorBackend {
    /// `DaisySP` basic oscillator backend.
    Basic,
    /// `DaisySP` variable-shape hard-sync backend.
    VariableShapeSync {
        /// Sync ratio handle for the hard-sync oscillator.
        sync_ratio: ParameterHandle,
    },
    /// Rust phase-domain sine backend for distortion and feedback.
    PhaseDomain,
}

impl CompiledOscillatorBackend {
    /// Return the maximum frequency accepted by the selected oscillator backend.
    #[must_use]
    pub fn effective_max_frequency(self, sample_rate: f64) -> f32 {
        let ratio = match self {
            Self::Basic => BASIC_FREQUENCY_LIMIT_RATIO,
            Self::VariableShapeSync { .. } | Self::PhaseDomain => {
                PHASE_DOMAIN_FREQUENCY_LIMIT_RATIO
            }
        };
        effective_max_frequency(sample_rate, ratio)
    }
}

/// Static unison distribution prepared by the compiler.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledUnison {
    /// Detune coefficients in the signed zero-to-one range.
    pub detune_distribution: Box<[f32]>,
    /// Stereo pan coefficients in the signed zero-to-one range.
    pub pan_distribution: Box<[f32]>,
    /// Static phase offsets.
    pub phase_distribution: Box<[f32]>,
    /// Static phase spread used to build the offsets.
    pub phase_spread: f32,
    /// Normalization applied to the component sum.
    pub normalization: f32,
}

impl CompiledUnison {
    fn output_mode(&self) -> GeneratorOutputMode {
        if self.detune_distribution.len() == 1 {
            GeneratorOutputMode::Mono
        } else {
            GeneratorOutputMode::Stereo
        }
    }
}

/// Compiled oscillator settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledOscillator {
    /// Waveform selected by the Definition.
    pub waveform: OscillatorWaveform,
    /// Phase behavior at Note On.
    pub phase_mode: PhaseMode,
    /// Initial phase used by instrument and note resets.
    pub phase: f32,
    /// Native backend selected by static Definition fields.
    pub backend: CompiledOscillatorBackend,
    /// Generator parameter bindings.
    pub parameters: CompiledOscillatorParameters,
    /// Whether a DC blocker is required after the nonlinear stages.
    pub dc_blocker: bool,
    /// Static Unison component configuration.
    pub unison: Arc<CompiledUnison>,
    /// Scope of the nonlinear oscillator stages.
    pub nonlinear_scope: NonlinearScopeDefinition,
}

/// Compiled noise settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledNoise {
    /// Spectral color selected by the Definition.
    pub color: NoiseColor,
    /// Deterministic Definition seed.
    pub seed: u64,
    /// Stereo correlation parameter handle.
    pub correlation: ParameterHandle,
    /// Stable hash of the owning layer identifier.
    pub layer_hash: u64,
    /// Sample-rate-specific Brown noise coefficient.
    pub brown_coefficient: f32,
    /// Sample-rate-specific Brown noise RMS normalization gain.
    pub brown_gain: f32,
}

/// Compiled deterministic excitation shared by physical generators.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompiledPhysicalExciter {
    /// A single-sample impulse.
    Impulse,
    /// A filtered deterministic noise burst.
    NoiseBurst {
        /// Burst duration in seconds.
        duration_seconds: f32,
        /// Low-pass brightness.
        brightness: f32,
        /// Explicit deterministic seed.
        seed: u64,
    },
    /// A single asymmetric raised-cosine hammer strike.
    Hammer {
        /// Pulse duration in seconds.
        duration_seconds: f32,
        /// Low-pass brightness.
        brightness: f32,
        /// Normalized time of the pulse peak.
        asymmetry: f32,
    },
}

/// Dynamic parameters owned by a physical string generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledPhysicalStringParameters {
    /// Nominal decay time handle.
    pub decay_seconds: ParameterHandle,
    /// Loop brightness handle.
    pub brightness: ParameterHandle,
    /// Dispersion stiffness handle.
    pub stiffness: ParameterHandle,
    /// Polarization coupling handle.
    pub coupling: ParameterHandle,
    /// Body resonance blend handle.
    pub body_resonance: ParameterHandle,
}

/// Compiled fractional-delay feedback string generator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledPhysicalString {
    /// Deterministic note-start excitation.
    pub exciter: CompiledPhysicalExciter,
    /// Dynamic parameter bindings.
    pub parameters: CompiledPhysicalStringParameters,
    /// Normalized pluck position along the string.
    pub pick_position: f32,
    /// Stable hash of the owning layer identifier.
    pub layer_hash: u64,
    /// Process-rate-derived safe frequency limit.
    pub effective_max_frequency: f32,
}

/// Dynamic parameters owned by a modal generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledModalParameters {
    /// Structure handle.
    pub structure: ParameterHandle,
    /// Brightness handle.
    pub brightness: ParameterHandle,
    /// Decay handle.
    pub decay: ParameterHandle,
    /// Strike position handle.
    pub position: ParameterHandle,
    /// Stereo width handle.
    pub stereo_width: ParameterHandle,
}

/// Compiled native modal resonator generator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledModal {
    /// Deterministic note-start excitation.
    pub exciter: CompiledPhysicalExciter,
    /// Fixed number of modes.
    pub mode_count: u8,
    /// Dynamic parameter bindings.
    pub parameters: CompiledModalParameters,
    /// Stable hash of the owning layer identifier.
    pub layer_hash: u64,
    /// Process-rate-derived safe frequency limit.
    pub effective_max_frequency: f32,
}

/// Parameter handles owned by an Additive Generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledAdditiveParameters {
    /// Spectrum A/B morph handle.
    pub morph: ParameterHandle,
    /// Spectrum tilt handle.
    pub spectrum_tilt: ParameterHandle,
    /// Global inharmonicity handle.
    pub inharmonicity: ParameterHandle,
}

/// Compiled static and envelope settings for one Additive partial.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledAdditivePartial {
    /// Stable Definition identifier.
    pub id: String,
    /// Frequency ratio relative to the played note.
    pub ratio: f32,
    /// Spectrum A amplitude.
    pub amplitude_a: f32,
    /// Spectrum B amplitude.
    pub amplitude_b: f32,
    /// Initial phase in cycles.
    pub phase: f32,
    /// Optional sample-rate-specific partial envelope.
    pub envelope: Option<CompiledAdsr>,
}

/// Compiled Additive Generator.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledAdditive {
    /// Partials in Definition order.
    pub partials: Box<[CompiledAdditivePartial]>,
    /// Phase behavior of the partials at Note On.
    pub phase_mode: PhaseMode,
    /// Dynamic parameter bindings.
    pub parameters: CompiledAdditiveParameters,
    /// Shared lookup table used by all voices of this generator.
    pub sine_table: Arc<[f32]>,
}

/// Parameter handles owned by a Formant Generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledFormantParameters {
    /// Vowel profile position handle.
    pub vowel_position: ParameterHandle,
    /// Formant center and bandwidth shift handle.
    pub formant_shift: ParameterHandle,
    /// Formant bandwidth multiplier handle.
    pub throat: ParameterHandle,
    /// Spectral amplitude slope handle.
    pub spectral_tilt: ParameterHandle,
    /// Breath-noise amount handle.
    pub aspiration: ParameterHandle,
}

/// Compiled static settings for one formant band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledFormantBand {
    /// Center frequency in hertz.
    pub frequency_hz: f32,
    /// Full width at half maximum in hertz.
    pub bandwidth_hz: f32,
    /// Relative gain in decibels.
    pub gain_db: f32,
}

/// Compiled formant profile with five corresponding bands.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledFormantProfile {
    /// Stable Definition identifier.
    pub id: String,
    /// Five bands in ascending frequency order.
    pub formants: [CompiledFormantBand; 5],
}

/// Compiled Formant Generator.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledFormant {
    /// Number of harmonic partials generated by the runtime.
    pub partial_count: usize,
    /// Phase behavior of the partials at Note On.
    pub phase_mode: PhaseMode,
    /// Profiles in Definition order.
    pub profiles: Box<[CompiledFormantProfile]>,
    /// Dynamic parameter bindings.
    pub parameters: CompiledFormantParameters,
    /// Shared lookup table used by all voices of this generator.
    pub sine_table: Arc<[f32]>,
    /// Stable hash of the owning layer identifier.
    pub layer_hash: u64,
}

/// Compiled sample configuration and prepared zones.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledSample {
    /// Note Off behavior for layers using this Sample Generator.
    pub note_off_behavior: SampleNoteOffBehavior,
    /// Normalization configuration retained for inspection.
    pub normalize: Option<SampleNormalizationDefinition>,
    /// Zones in Definition order.
    pub zones: Box<[CompiledSampleZone]>,
    /// Round Robin groups in stable Definition order.
    pub groups: Box<[CompiledRoundRobinGroup]>,
    /// Latency measured from the prepared stretch backend.
    pub stretch_latency: Option<CompiledStretchLatency>,
}

impl CompiledSample {
    /// Return the fixed output layout required by the prepared zones.
    #[must_use]
    pub fn output_mode(&self) -> GeneratorOutputMode {
        if self
            .zones
            .iter()
            .filter_map(|zone| zone.source.as_deref())
            .any(|source| {
                matches!(
                    source.audio().channels,
                    PreparedAudioChannels::Stereo { .. }
                )
            })
        {
            GeneratorOutputMode::Stereo
        } else {
            GeneratorOutputMode::Mono
        }
    }
}

/// Dynamic parameter handles owned by a compiled Granular Generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledGranularParameters {
    /// Grain source position handle.
    pub position: ParameterHandle,
    /// Grain duration in seconds handle.
    pub grain_size: ParameterHandle,
    /// Grain density per second handle.
    pub density: ParameterHandle,
    /// Grain pitch offset in cents handle.
    pub pitch: ParameterHandle,
    /// Source position randomization handle.
    pub randomness: ParameterHandle,
    /// Per-grain stereo spread handle.
    pub pan_spread: ParameterHandle,
}

/// Compiled granular generator and its shared prepared source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledGranular {
    /// Prepared source and octave pyramid shared by all voices.
    pub source: Option<Arc<PreparedAudioSource>>,
    /// Asset path as written in the Definition.
    pub asset_path: String,
    /// Whether the Definition supplied an asset hash.
    pub asset_sha256_specified: bool,
    /// MIDI note represented by the source recording.
    pub root_note: u8,
    /// Inclusive region start in prepared frames.
    pub start_frame: usize,
    /// Exclusive region end in prepared frames.
    pub end_frame: usize,
    /// Dynamic parameter bindings.
    pub parameters: CompiledGranularParameters,
    /// Grain window shape.
    pub window: GranularWindow,
    /// Explicit deterministic grain seed.
    pub seed: u64,
    /// Stable hash of the owning layer identifier.
    pub layer_hash: u64,
    /// Maximum active grains per voice.
    pub grain_pool_limit: usize,
}

/// Duration unit resolved for one Wave Sequence step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompiledWaveSequenceDuration {
    /// Tempo-independent duration in seconds.
    Seconds(f64),
    /// Tempo-dependent duration in quarter-note beats.
    Beats(f64),
}

/// Asset playback mode resolved for one Wave Sequence step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledWaveSequenceStepPlayback {
    /// Read the region once and then output silence.
    OneShot,
    /// Repeat the region until the step ends.
    Loop,
}

/// One prepared Wave Sequence step.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledWaveSequenceStep {
    /// Stable Definition identifier.
    pub id: String,
    /// Prepared source and octave pyramid, absent when the asset or region is unavailable.
    pub source: Option<Arc<PreparedAudioSource>>,
    /// Asset path as written in the Definition.
    pub asset_path: String,
    /// Inclusive region start in prepared frames.
    pub start_frame: usize,
    /// Exclusive region end in prepared frames.
    pub end_frame: usize,
    /// Step duration and its unit.
    pub duration: CompiledWaveSequenceDuration,
    /// Playback mode inside the step.
    pub playback: CompiledWaveSequenceStepPlayback,
    /// Playback direction inside the step region.
    pub playback_direction: CompiledSampleDirection,
    /// Linear step gain.
    pub gain: f32,
    /// Step pitch offset in cents.
    pub pitch_cents: f32,
}

impl CompiledWaveSequenceStep {
    /// Return whether this step can read an audio source.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.source.is_some()
    }
}

/// Compiled Wave Sequence configuration and immutable step data.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledWaveSequence {
    /// MIDI note represented by the sequence assets.
    pub root_note: u8,
    /// Order in which steps are selected.
    pub direction: WaveSequenceDirection,
    /// Whether the sequence repeats after reaching an end.
    pub loop_sequence: bool,
    /// Constant-power overlap ratio between adjacent steps.
    pub crossfade: f32,
    /// Steps in Definition order, including unavailable silence steps.
    pub steps: Arc<[CompiledWaveSequenceStep]>,
}

impl CompiledWaveSequence {
    /// Return the fixed output layout required by available steps.
    #[must_use]
    pub fn output_mode(&self) -> GeneratorOutputMode {
        if self.steps.iter().any(|step| {
            step.source.as_deref().is_some_and(|source| {
                matches!(
                    source.audio().channels,
                    PreparedAudioChannels::Stereo { .. }
                )
            })
        }) {
            GeneratorOutputMode::Stereo
        } else {
            GeneratorOutputMode::Mono
        }
    }
}

/// Compiled Sample Zone and its prepared Asset.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledSampleZone {
    /// Stable Definition identifier.
    pub id: String,
    /// Prepared mono or stereo source and octave pyramid, absent when the asset could not be loaded.
    pub source: Option<Arc<PreparedAudioSource>>,
    /// MIDI note represented by the source recording.
    pub root_note: u8,
    /// Whether MIDI note changes alter the sample playback pitch.
    pub pitch_tracking: bool,
    /// User-specified zone gain in decibels.
    pub gain_db: f32,
    /// Gain in decibels supplied by normalization.
    pub normalize_gain_db: f32,
    /// Combined zone and normalization gain in decibels.
    pub effective_gain_db: f32,
    /// Combined zone and normalization gain as a linear amplitude.
    pub gain_linear: f32,
    /// Lowest accepted MIDI note.
    pub key_min: u8,
    /// Highest accepted MIDI note.
    pub key_max: u8,
    /// Lowest accepted MIDI velocity.
    pub velocity_min: u8,
    /// Highest accepted MIDI velocity.
    pub velocity_max: u8,
    /// Compiled Round Robin group handle.
    pub group: Option<usize>,
    /// Compiled playback region.
    pub playback: CompiledSamplePlayback,
    /// Path as written in the Definition.
    pub asset_path: String,
}

/// Source metadata retained by a prepared Wavetable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavetableSourceMetadata {
    /// Source sample rate, retained for inspection but not used as pitch data.
    pub source_sample_rate: u32,
    /// Source channel count before downmixing.
    pub source_channels: usize,
    /// Source bit depth when supplied by the decoder.
    pub bits_per_sample: Option<u32>,
    /// Number of frames in the source asset.
    pub source_frames: usize,
}

/// One band-limited frame with interpolation guard samples.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedWavetableFrame {
    /// Interpolation layout containing the previous and following samples.
    pub guarded_samples: Box<[f32]>,
}

/// One harmonic-limited Wavetable band.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedWavetableBand {
    /// Highest harmonic retained in this band.
    pub max_harmonic: usize,
    /// Frames in Definition asset order.
    pub frames: Box<[PreparedWavetableFrame]>,
}

/// Compile-time Wavetable data shared by all voices.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedWavetable {
    /// Samples in one periodic frame.
    pub frame_length: usize,
    /// Number of frames in the source asset.
    pub frame_count: usize,
    /// Harmonic-limited bands ordered from widest to narrowest.
    pub bands: Box<[PreparedWavetableBand]>,
    /// Source metadata retained for inspection.
    pub source_metadata: WavetableSourceMetadata,
}

/// Parameter handles owned by a Wavetable generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledWavetableParameters {
    /// Frame-position handle.
    pub position: ParameterHandle,
    /// Optional dynamic unison detune handle.
    pub unison_detune: Option<ParameterHandle>,
    /// Optional dynamic stereo spread handle.
    pub unison_spread: Option<ParameterHandle>,
}

/// Compiled Wavetable settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledWavetable {
    /// Prepared asset, absent when the asset is unavailable.
    pub prepared: Option<Arc<PreparedWavetable>>,
    /// Samples in one periodic frame as specified by the Definition.
    pub frame_length: usize,
    /// Phase behavior at Note On.
    pub phase_mode: PhaseMode,
    /// Initial phase.
    pub phase: f32,
    /// Compile-time frame phase normalization.
    pub frame_phase_mode: WavetableFramePhaseMode,
    /// Process-rate-derived frequency limit used for band selection.
    pub effective_max_frequency: f32,
    /// Generator parameter bindings.
    pub parameters: CompiledWavetableParameters,
    /// Static Unison component configuration.
    pub unison: Arc<CompiledUnison>,
    /// Asset path as written in the Definition.
    pub asset_path: String,
    /// Whether the Definition supplied an asset hash.
    pub asset_sha256_specified: bool,
}

/// Dynamic parameter handles owned by a Spectral Generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledSpectralParameters {
    /// Normalized source position handle.
    pub position: ParameterHandle,
    /// Source scan freeze handle.
    pub freeze: ParameterHandle,
    /// Temporal magnitude blur handle.
    pub blur: ParameterHandle,
    /// Frequency translation handle.
    pub shift: ParameterHandle,
    /// Optional A/B morph handle.
    pub morph: Option<ParameterHandle>,
}

/// Compiled spectral source and fixed resynthesis plan.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledSpectral {
    /// Prepared primary source, absent when preparation failed.
    pub source: Option<Arc<PreparedSpectralAsset>>,
    /// Prepared optional morph source, absent when the Definition source is unavailable.
    pub source_b: Option<Arc<PreparedSpectralAsset>>,
    /// Primary asset path as written in the Definition.
    pub asset_a_path: String,
    /// Whether the primary Definition supplied an asset hash.
    pub asset_a_sha256_specified: bool,
    /// Optional second asset path retained for inspection.
    pub asset_b_path: Option<String>,
    /// Whether the second Definition supplied an asset hash.
    pub asset_b_sha256_specified: bool,
    /// MIDI note represented by the primary source.
    pub root_note: u8,
    /// FFT size used for the prepared source.
    pub fft_size: usize,
    /// Fixed hop size used by the prepared source.
    pub hop_size: usize,
    /// Phase behavior at Note On.
    pub phase_mode: PhaseMode,
    /// Dynamic parameter bindings.
    pub parameters: CompiledSpectralParameters,
    /// Shared inverse FFT plan and synthesis window.
    pub synthesis_plan: Arc<SpectralSynthesisPlan>,
    /// Reported algorithmic latency.
    pub latency_frames: usize,
}

impl CompiledSpectral {
    /// Return the prepared source channel layout, or mono while unavailable.
    #[must_use]
    pub fn output_mode(&self) -> GeneratorOutputMode {
        match self.source.as_ref().map(|source| source.channels) {
            Some(2) => GeneratorOutputMode::Stereo,
            _ => GeneratorOutputMode::Mono,
        }
    }
}

/// Compiled operator connection topology.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledOperatorTopology {
    /// Operator evaluation order from modulator to carrier.
    pub evaluation_order: [u8; 4],
    /// Bit mask of incoming operator connections for each destination.
    pub incoming_masks: [u8; 4],
    /// Bit mask of operators contributing to the final output.
    pub carrier_mask: u8,
    /// Normalization applied to the carrier sum.
    pub carrier_normalization: f32,
}

/// Parameter handles owned by one compiled operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledOperatorParameters {
    /// Frequency ratio handle.
    pub ratio: ParameterHandle,
    /// Detune handle.
    pub detune: ParameterHandle,
    /// Carrier level handle.
    pub level: Option<ParameterHandle>,
    /// Modulation amount handle.
    pub modulation_amount: Option<ParameterHandle>,
    /// Self-feedback handle.
    pub feedback: Option<ParameterHandle>,
}

/// Compiled static and envelope settings for one operator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledOperator {
    /// Sample-rate-specific operator envelope.
    pub envelope: CompiledAdsr,
    /// Initial phase.
    pub phase: f32,
}

/// Compiled four-operator modulation generator.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledOperatorModulation {
    /// Audio-rate interaction mode.
    pub mode: OperatorModulationMode,
    /// Definition algorithm retained for inspection.
    pub algorithm: OperatorAlgorithm,
    /// Resolved fixed topology.
    pub topology: CompiledOperatorTopology,
    /// Four compiled operators in user-facing order.
    pub operators: [CompiledOperator; 4],
    /// Phase behavior of the operators at Note On.
    pub phase_mode: PhaseMode,
    /// Dynamic parameter handles for each operator.
    pub parameters: [CompiledOperatorParameters; 4],
    /// Optional dynamic unison detune handle.
    pub unison_detune: Option<ParameterHandle>,
    /// Optional dynamic stereo spread handle.
    pub unison_spread: Option<ParameterHandle>,
    /// Static Unison component configuration.
    pub unison: Arc<CompiledUnison>,
    /// Safe operator frequency limit for this process sample rate.
    pub effective_max_frequency: f32,
    /// Oversampling factor applied to the operator engine.
    pub oversampling: OversamplingModeDefinition,
}

impl CompiledSampleZone {
    /// Return whether the zone has a prepared source and can be selected.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.source.is_some()
    }
}

/// Playback direction resolved for the Sample Runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledSampleDirection {
    /// Advance the cursor toward the region end.
    Forward,
    /// Advance the cursor toward the region start.
    Reverse,
}

/// Loop region in prepared frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledSampleLoop {
    /// Inclusive loop start frame.
    pub start_frame: usize,
    /// Exclusive loop end frame.
    pub end_frame: usize,
    /// Constant-power crossfade length in frames.
    pub crossfade_frames: usize,
}

/// Sample playback configuration in prepared frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledSamplePlayback {
    /// Playback direction.
    pub direction: CompiledSampleDirection,
    /// Inclusive region start frame.
    pub start_frame: usize,
    /// Exclusive region end frame.
    pub end_frame: usize,
    /// Optional loop inside the region.
    pub loop_region: Option<CompiledSampleLoop>,
    /// Time behavior in prepared frame coordinates.
    pub time: CompiledSampleTime,
}

/// Time behavior resolved for Sample Runtime.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompiledSampleTime {
    /// Couple pitch and duration through ordinary resampling.
    Resample,
    /// Keep pitch independent from duration with a fixed output ratio.
    FixedStretch {
        /// Output duration divided by source duration.
        duration_ratio: f64,
        /// Shared formant and spectral controls.
        options: SampleStretchOptions,
    },
    /// Derive the output ratio from the process tempo.
    TempoSync {
        /// Source tempo in beats per minute.
        source_bpm: f64,
        /// Shared formant and spectral controls.
        options: SampleStretchOptions,
    },
}

impl CompiledSampleTime {
    /// Return whether this mode uses the native stretch backend.
    #[must_use]
    pub(crate) const fn uses_stretch(self) -> bool {
        !matches!(self, Self::Resample)
    }

    /// Return the shared stretch controls for stretched modes.
    #[must_use]
    pub const fn stretch_options(self) -> Option<SampleStretchOptions> {
        match self {
            Self::Resample => None,
            Self::FixedStretch { options, .. } | Self::TempoSync { options, .. } => Some(options),
        }
    }
}

/// Latency reported by one prepared stretch preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompiledStretchPresetLatency {
    /// Input-side latency in frames.
    pub input_frames: usize,
    /// Output-side latency in frames.
    pub output_frames: usize,
}

/// Latency reported by the stretch presets prepared for a Sample Generator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompiledStretchLatency {
    /// Per-preset measurements ordered Default, Percussive, Pad.
    pub presets: [Option<CompiledStretchPresetLatency>; 3],
}

impl CompiledStretchLatency {
    /// Return the measurement for one preset, or `None` when it is unused.
    #[must_use]
    pub(crate) fn for_preset(
        self,
        preset: SampleStretchPreset,
    ) -> Option<CompiledStretchPresetLatency> {
        self.presets[preset.index()]
    }

    /// Return the largest prepared input latency.
    #[must_use]
    pub(crate) fn max_input_frames(self) -> usize {
        self.presets
            .iter()
            .flatten()
            .fold(0, |maximum, latency| maximum.max(latency.input_frames))
    }

    /// Return the largest prepared output latency.
    #[must_use]
    pub(crate) fn max_output_frames(self) -> usize {
        self.presets
            .iter()
            .flatten()
            .fold(0, |maximum, latency| maximum.max(latency.output_frames))
    }
}

/// Compiled Round Robin group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledRoundRobinGroup {
    /// Stable Definition identifier.
    pub id: String,
    /// Members with successfully prepared assets.
    pub enabled_member_zone_indices: Box<[usize]>,
}

/// Sample-rate-specific ADSR settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledAdsr {
    /// Attack duration in frames.
    pub attack_samples: usize,
    /// Decay duration in frames.
    pub decay_samples: usize,
    /// Sustain amplitude.
    pub sustain_level: f32,
    /// Release duration in frames.
    pub release_samples: usize,
    /// Attack segment shape.
    pub attack_curve: AdsrCurve,
    /// Decay segment shape.
    pub decay_curve: AdsrCurve,
    /// Release segment shape.
    pub release_curve: AdsrCurve,
    /// Exponential rate derived from the decay depth in decibels.
    pub curve_k: f32,
    /// Reciprocal of the curve's unit-elevation gain `1 - e^-k`.
    pub curve_norm_inv: f32,
}

/// Convert a definition stretch preset to the native backend preset.
#[must_use]
pub fn stretch_backend_preset(preset: SampleStretchPreset) -> sonalloy_dsp_sys::StretchPreset {
    match preset {
        SampleStretchPreset::Default => sonalloy_dsp_sys::StretchPreset::Default,
        SampleStretchPreset::Percussive => sonalloy_dsp_sys::StretchPreset::Percussive,
        SampleStretchPreset::Pad => sonalloy_dsp_sys::StretchPreset::Pad,
    }
}
