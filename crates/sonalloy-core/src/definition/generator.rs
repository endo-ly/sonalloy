use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize};

use super::processor::{OversamplingModeDefinition, default_oversampling_2x};
use super::range_message;
use super::{LayerTriggerDefinition, LayerTriggerEvent, validate_range};
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::parameter::generator::{
    ADDITIVE_INHARMONICITY, ADDITIVE_MORPH, ADDITIVE_SPECTRUM_TILT, FORMANT_SPECTRAL_TILT,
    FORMANT_THROAT, FORMANT_VOWEL_POSITION, GRAIN_DENSITY, GRAIN_PAN_SPREAD, GRAIN_RANDOMNESS,
    GRAIN_SIZE, GRANULAR_POSITION, MODAL_BRIGHTNESS, MODAL_DECAY, MODAL_POSITION,
    MODAL_STEREO_WIDTH, MODAL_STRUCTURE, NOISE_CORRELATION, OSCILLATOR_FEEDBACK, PHASE_DISTORTION,
    PHYSICAL_STRING_BODY_RESONANCE, PHYSICAL_STRING_BRIGHTNESS, PHYSICAL_STRING_COUPLING,
    PHYSICAL_STRING_DECAY_SECONDS, PHYSICAL_STRING_STIFFNESS, PULSE_WIDTH, SPECTRAL_BLUR,
    SPECTRAL_FREEZE, SPECTRAL_MORPH, SPECTRAL_POSITION, SPECTRAL_SHIFT, SYNC_RATIO, UNISON_SPREAD,
    WAVEFOLD, WAVESHAPE, WAVETABLE_POSITION,
};
use crate::parameter::is_component_id;

pub(crate) const MAX_PARTIALS: usize = 64;
pub(crate) const PHYSICAL_EXCITER_DURATION_SECONDS_MIN: f32 = 0.0005;
pub(crate) const PHYSICAL_EXCITER_DURATION_SECONDS_MAX: f32 = 0.100;
pub(crate) const HAMMER_DURATION_SECONDS_MIN: f32 = 0.0005;
pub(crate) const HAMMER_DURATION_SECONDS_MAX: f32 = 0.050;
pub(crate) const HAMMER_ASYMMETRY_MIN: f32 = 0.1;
pub(crate) const HAMMER_ASYMMETRY_MAX: f32 = 0.9;
const PHYSICAL_STRING_PICK_POSITION_MIN: f32 = 0.05;
const PHYSICAL_STRING_PICK_POSITION_MAX: f32 = 0.50;

pub(crate) const STRETCH_FORMANT_SEMITONES_MIN: f32 = -24.0;
pub(crate) const STRETCH_FORMANT_SEMITONES_MAX: f32 = 24.0;
pub(crate) const STRETCH_FORMANT_BASE_HZ_MIN: f32 = 20.0;
pub(crate) const STRETCH_FORMANT_BASE_HZ_MAX: f32 = 4_000.0;
pub(crate) const STRETCH_TONALITY_LIMIT_HZ_MIN: f32 = 200.0;
pub(crate) const STRETCH_TONALITY_LIMIT_HZ_MAX: f32 = 20_000.0;
pub(crate) const OPERATOR_RATIO_MIN: f32 = 0.25;
pub(crate) const OPERATOR_RATIO_MAX: f32 = 32.0;
pub(crate) const OPERATOR_DETUNE_MIN: f32 = -100.0;
pub(crate) const OPERATOR_DETUNE_MAX: f32 = 100.0;
pub(crate) const OPERATOR_LEVEL_MIN: f32 = 0.0;
pub(crate) const OPERATOR_LEVEL_MAX: f32 = 1.0;
pub(crate) const OPERATOR_PHASE_MIN: f32 = 0.0;
pub(crate) const OPERATOR_PHASE_MAX: f32 = 1.0;
pub(crate) const OPERATOR_PHASE_FREQUENCY_AMOUNT_MIN: f32 = 0.0;
pub(crate) const OPERATOR_PHASE_FREQUENCY_AMOUNT_MAX: f32 = 8.0;
pub(crate) const OPERATOR_AM_RING_AMOUNT_MIN: f32 = 0.0;
pub(crate) const OPERATOR_AM_RING_AMOUNT_MAX: f32 = 1.0;
pub(crate) const OPERATOR_FEEDBACK_MIN: f32 = 0.0;
pub(crate) const OPERATOR_FEEDBACK_MAX: f32 = 1.0;

/// Shortest attack and release applied when an envelope declares zero duration.
pub(crate) const DEFAULT_DECLICK_FLOOR_SECONDS: f32 = 0.0005;

/// Shape of one envelope segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdsrCurve {
    /// Fast initial movement that settles slowly.
    Logarithmic,
    /// Constant slope.
    Linear,
    /// Slow initial movement that accelerates toward the endpoint.
    Exponential,
    /// Symmetric easing at both endpoints.
    SCurve,
}

/// Phase behavior of a generator at Note On.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseMode {
    /// Restart every component at its initial phase.
    #[default]
    Reset,
    /// Continue every component from its current phase.
    FreeRun,
    /// Derive a fresh deterministic phase from the note and component identity.
    RandomDeterministic,
}

/// Detune spacing of a unison bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnisonDetuneCurve {
    /// Dense near the center and wide at the edges.
    #[default]
    SuperSaw,
    /// Even spacing from edge to edge.
    Linear,
}

/// Generator variants in the Definition model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratorDefinition {
    /// A DaisySP-backed oscillator.
    Oscillator(OscillatorDefinition),
    /// A deterministic stereo noise generator.
    Noise(NoiseDefinition),
    /// A deterministic fractional-delay feedback string model.
    PhysicalString(PhysicalStringDefinition),
    /// A deterministic modal resonator with a stereo mode bank.
    Modal(ModalDefinition),
    /// A directly specified bank of sine partials.
    Additive(AdditiveDefinition),
    /// A harmonic bank shaped by interpolated formant profiles.
    Formant(FormantDefinition),
    /// A mapped sample instrument loaded during compilation.
    Sample(SampleDefinition),
    /// A deterministic grain-based reconstruction of a prepared audio asset.
    Granular(GranularDefinition),
    /// A time-ordered sequence of prepared audio assets.
    WaveSequence(WaveSequenceDefinition),
    /// A band-limited wavetable prepared from a mono or stereo asset.
    Wavetable(WavetableDefinition),
    /// A spectral asset reconstructed through fixed STFT frames.
    Spectral(SpectralDefinition),
    /// A fixed-topology four-operator modulation generator.
    OperatorModulation(OperatorModulationDefinition),
}

/// Oscillator generator settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OscillatorDefinition {
    /// Selected waveform.
    pub waveform: OscillatorWaveform,
    /// Phase behavior at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
    /// Initial oscillator phase in the inclusive zero-to-one range.
    pub phase: f32,
    /// Optional hard-sync configuration.
    #[serde(default)]
    pub hard_sync: Option<HardSyncDefinition>,
    /// Optional generator waveshaping configuration.
    #[serde(default)]
    pub waveshaping: Option<WaveshapingDefinition>,
    /// Optional sine phase-distortion configuration.
    #[serde(default)]
    pub phase_distortion: Option<PhaseDistortionDefinition>,
    /// Optional post-waveshaping Wavefolder configuration.
    #[serde(default)]
    pub wavefold: Option<WavefoldDefinition>,
    /// Optional one-sample phase feedback configuration.
    #[serde(default)]
    pub feedback: Option<OscillatorFeedbackDefinition>,
    /// Optional unison configuration.
    #[serde(default)]
    pub unison: Option<UnisonDefinition>,
    /// Scope of the nonlinear waveshaping and wavefolding stages.
    #[serde(default)]
    pub nonlinear_scope: NonlinearScopeDefinition,
}

/// Scope of the nonlinear oscillator stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NonlinearScopeDefinition {
    /// Apply the nonlinear stages once after the unison sum.
    #[default]
    PostMix,
    /// Apply the nonlinear stages to each unison voice before the sum.
    PerVoice,
}

/// Hard-sync oscillator settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HardSyncDefinition {
    /// Slave-to-master frequency ratio.
    pub ratio: f32,
}

/// Generator waveshaping settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveshapingDefinition {
    /// Normalized waveshaping amount.
    pub amount: f32,
}

/// Sine phase-distortion settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseDistortionDefinition {
    /// Normalized phase breakpoint displacement.
    pub amount: f32,
}

/// `DaisySP` Wavefolder settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WavefoldDefinition {
    /// Normalized Wavefolder amount.
    pub amount: f32,
}

/// One-sample oscillator feedback settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OscillatorFeedbackDefinition {
    /// Normalized previous-output feedback amount.
    pub amount: f32,
}

/// Oscillator unison settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnisonDefinition {
    /// Number of oscillator components.
    pub voices: u8,
    /// Maximum symmetric detune in cents.
    pub detune_cents: f32,
    /// Detune spacing between the center and the edges.
    #[serde(default)]
    pub detune_curve: UnisonDetuneCurve,
    /// Dynamic stereo spread.
    pub stereo_spread: f32,
    /// Static phase spread.
    pub phase_spread: f32,
}

/// Noise generator settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoiseDefinition {
    /// Spectral color of the generated noise.
    pub color: NoiseColor,
    /// Deterministic stream seed.
    pub seed: u64,
    /// Shared-to-independent stereo mix in the inclusive zero-to-one range.
    pub stereo_correlation: f32,
}

/// Deterministic excitation used by the physical and modal generators.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhysicalExciterDefinition {
    /// A single-sample impulse.
    Impulse,
    /// A short deterministic noise burst with a one-pole brightness filter.
    NoiseBurst {
        /// Burst duration in seconds.
        duration_seconds: f32,
        /// Low-pass brightness in the inclusive zero-to-one range.
        brightness: f32,
        /// Deterministic excitation seed.
        seed: u64,
    },
    /// A single asymmetric raised-cosine hammer strike.
    Hammer {
        /// Pulse duration in seconds.
        duration_seconds: f32,
        /// Low-pass brightness in the inclusive zero-to-one range.
        brightness: f32,
        /// Normalized time of the pulse peak, between 0.1 and 0.9.
        #[serde(default = "default_hammer_asymmetry")]
        asymmetry: f32,
    },
}

const fn default_hammer_asymmetry() -> f32 {
    0.3
}

/// Fractional-delay feedback string generator settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalStringDefinition {
    /// Deterministic note-start excitation.
    pub exciter: PhysicalExciterDefinition,
    /// Nominal decay time in seconds.
    pub decay_seconds: f32,
    /// Low-pass loop brightness.
    pub brightness: f32,
    /// Four-stage first-order all-pass dispersion amount.
    pub stiffness: f32,
    /// Normalized pluck position along the string.
    #[serde(default = "default_pick_position")]
    pub pick_position: f32,
    /// Coupling amount between the two string polarizations.
    #[serde(default = "default_coupling")]
    pub coupling: f32,
    /// Dry-to-body resonance blend.
    #[serde(default)]
    pub body_resonance: f32,
}

const fn default_pick_position() -> f32 {
    0.20
}

const fn default_coupling() -> f32 {
    0.25
}

/// Modal resonator generator settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalDefinition {
    /// Deterministic note-start excitation.
    pub exciter: PhysicalExciterDefinition,
    /// Fixed number of resonant modes.
    pub mode_count: u8,
    /// Resonator structure control.
    pub structure: f32,
    /// Resonator brightness control.
    pub brightness: f32,
    /// Resonator damping control.
    pub decay: f32,
    /// Normalized strike position along the resonator.
    #[serde(default = "default_modal_position")]
    pub position: f32,
    /// Stereo spread of the mode bank.
    #[serde(default = "default_modal_stereo_width")]
    pub stereo_width: f32,
}

const fn default_modal_position() -> f32 {
    0.15
}

const fn default_modal_stereo_width() -> f32 {
    0.60
}

/// Additive generator settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdditiveDefinition {
    /// Phase behavior of every partial at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
    /// Amplitude interpolation between Spectrum A and Spectrum B.
    pub morph: f32,
    /// Spectral amplitude slope in decibels per octave.
    pub spectrum_tilt_db_per_octave: f32,
    /// Progressive ratio stretch applied to higher partials.
    pub inharmonicity: f32,
    /// Ordered partial definitions.
    pub partials: Vec<AdditivePartialDefinition>,
}

/// One additive sine partial.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdditivePartialDefinition {
    /// Stable identifier used by inspection and diagnostics.
    pub id: String,
    /// Frequency ratio relative to the played note.
    pub ratio: f32,
    /// Spectrum A amplitude.
    pub amplitude_a: f32,
    /// Spectrum B amplitude.
    pub amplitude_b: f32,
    /// Initial phase in cycles.
    pub phase: f32,
    /// Optional partial-local amplitude envelope.
    #[serde(default)]
    pub envelope: Option<AdsrDefinition>,
}

/// Formant generator settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormantDefinition {
    /// Phase behavior of the harmonic bank at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
    /// Number of harmonic partials generated by the formant bank.
    pub partial_count: u8,
    /// Position between the first and last formant profiles.
    pub vowel_position: f32,
    /// Frequency shift applied to all formant centers and bandwidths, in cents.
    pub formant_shift_cents: f32,
    /// Global bandwidth control for the formant bands.
    pub throat: f32,
    /// Spectral amplitude slope in decibels per octave.
    pub spectral_tilt_db_per_octave: f32,
    /// Deterministic breath-noise amount added to the harmonic bank.
    #[serde(default)]
    pub aspiration: f32,
    /// Ordered formant profiles used for static vowels and morphing.
    pub profiles: Vec<FormantProfileDefinition>,
}

/// One named point in a formant morph path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormantProfileDefinition {
    /// Stable identifier used by inspection and diagnostics.
    pub id: String,
    /// Five ascending formant bands.
    pub formants: Vec<FormantBandDefinition>,
}

/// One Gaussian-like formant band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormantBandDefinition {
    /// Center frequency in hertz.
    pub frequency_hz: f32,
    /// Full width at half maximum in hertz.
    pub bandwidth_hz: f32,
    /// Relative band gain in decibels.
    pub gain_db: f32,
}

/// Sample generator settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleDefinition {
    /// Sample interpolation mode.
    pub interpolation: SampleInterpolation,
    /// Behavior when the note that started the layer ends.
    #[serde(default, skip_serializing_if = "is_sample_note_off_release")]
    pub note_off_behavior: SampleNoteOffBehavior,
    /// Optional compile-time gain matching for sample zones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalize: Option<SampleNormalizationDefinition>,
    /// Ordered key, velocity, and playback zones.
    pub zones: Vec<SampleZoneDefinition>,
}

/// Sample behavior after the triggering note is released.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleNoteOffBehavior {
    /// Begin the layer envelope release when Note Off arrives.
    #[default]
    Release,
    /// Continue playing to the end of the sample region.
    Ignore,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip predicates receive a reference.
fn is_sample_note_off_release(value: &SampleNoteOffBehavior) -> bool {
    *value == SampleNoteOffBehavior::Release
}

/// Compile-time sample level matching settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleNormalizationDefinition {
    /// Whether each zone or the whole generator shares a measured gain.
    pub scope: SampleNormalizationScope,
    /// Audio level measurement used to calculate gain.
    pub measure: SampleNormalizationMeasure,
    /// Desired measured level in dBFS.
    pub target_db: f32,
    /// Zone used as the measurement reference when scope is `layer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_zone: Option<String>,
}

/// Zones to which one normalization measurement is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleNormalizationScope {
    /// Measure and adjust every zone independently.
    Zone,
    /// Measure one reference zone and apply its gain to every zone.
    Layer,
}

/// Audio level measurement used by sample normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleNormalizationMeasure {
    /// Highest absolute sample value in the playback region.
    Peak,
    /// RMS of active frames in the playback region.
    RmsActive,
}

/// Grain amplitude window shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GranularWindow {
    /// Symmetric raised-cosine window.
    #[default]
    Hann,
    /// Flat-top raised-cosine window with tapered edges.
    Tukey,
    /// Truncated Gaussian window with zeroed endpoints.
    Gaussian,
}

/// Granular generator settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GranularDefinition {
    /// Referenced mono or stereo audio asset.
    pub asset: AssetReference,
    /// MIDI note represented by the source recording.
    pub root_note: u8,
    /// Region from which grains are selected, expressed in source seconds.
    pub region: SampleRegionDefinition,
    /// Initial normalized position inside the region.
    pub position: f32,
    /// Grain duration in seconds.
    pub grain_size: f32,
    /// Grain density in grains per second.
    pub density: f32,
    /// Grain pitch offset in cents.
    pub pitch: f32,
    /// Normalized source-position randomization amount.
    pub randomness: f32,
    /// Normalized per-grain stereo spread.
    pub pan_spread: f32,
    /// Shape of the grain amplitude window.
    #[serde(default)]
    pub window: GranularWindow,
    /// Explicit deterministic grain seed.
    pub seed: u64,
}

/// A sequence of audio steps played by one Generator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveSequenceDefinition {
    /// MIDI note represented by the sequence assets.
    pub root_note: u8,
    /// Order in which steps are selected.
    pub direction: WaveSequenceDirection,
    /// Whether the sequence returns to its first step after reaching an end.
    #[serde(rename = "loop")]
    pub loop_sequence: bool,
    /// Constant-power overlap ratio between adjacent steps.
    pub crossfade: f32,
    /// Ordered sequence steps.
    pub steps: Vec<WaveSequenceStepDefinition>,
}

/// Sequence order used to select steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveSequenceDirection {
    /// Select steps from the first to the last.
    Forward,
    /// Select steps from the last to the first.
    Reverse,
    /// Traverse from the first to the last and back without repeating endpoints.
    PingPong,
}

/// One time-bounded Wave Sequence step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveSequenceStepDefinition {
    /// Stable identifier within the sequence.
    pub id: String,
    /// Referenced mono or stereo audio asset.
    pub asset: AssetReference,
    /// Region selected from the prepared asset.
    pub region: SampleRegionDefinition,
    /// Duration of the step in seconds or beats.
    pub duration: WaveSequenceDurationDefinition,
    /// Playback mode for the asset inside the step.
    pub playback: WaveSequenceStepPlayback,
    /// Cursor direction through the step region.
    pub playback_direction: SamplePlaybackDirection,
    /// Step gain in decibels.
    pub gain_db: f32,
    /// Step pitch offset in cents.
    pub pitch_cents: f32,
}

/// Duration unit used by a Wave Sequence step.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum WaveSequenceDurationDefinition {
    /// A tempo-independent duration in seconds.
    Seconds {
        /// Duration in seconds.
        value: f32,
    },
    /// A duration that follows the current process tempo.
    Beats {
        /// Duration in quarter-note beats.
        value: f32,
    },
}

/// Asset playback mode inside one sequence step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveSequenceStepPlayback {
    /// Read the region once and output silence after it ends.
    OneShot,
    /// Repeat the region until the step duration ends.
    Loop,
}

/// Channel selection mode used when preparing mono assets from stereo WAV files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonoChannelMode {
    /// Average left and right channels `(L + R) / 2`.
    #[default]
    Mid,
    /// Extract the left channel only.
    Left,
    /// Extract the right channel only.
    Right,
}

/// Compile-time phase normalization mode for wavetable frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WavetableFramePhaseMode {
    /// Keep source frame phases unmodified.
    #[default]
    Preserve,
    /// Rotate each frame's spectrum so the fundamental sits at sine zero-crossing (-pi/2).
    AlignFundamental,
    /// Convert each frame to its minimum-phase equivalent via real cepstrum.
    MinimumPhase,
}

/// Wavetable generator settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WavetableDefinition {
    /// Referenced WAV containing one or more consecutive frames.
    pub asset: AssetReference,
    /// Number of samples in one periodic frame.
    pub frame_length: u16,
    /// Channel extraction mode applied when the source WAV is stereo.
    #[serde(default)]
    pub channel_mode: MonoChannelMode,
    /// Initial position between the first and last frame.
    pub position: f32,
    /// Phase behavior at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
    /// Initial phase in the inclusive zero-to-one range.
    pub phase: f32,
    /// Compile-time phase normalization applied to every frame.
    #[serde(default)]
    pub frame_phase_mode: WavetableFramePhaseMode,
    /// Optional wavetable unison configuration.
    #[serde(default)]
    pub unison: Option<UnisonDefinition>,
}

/// Spectral analysis and resynthesis settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpectralDefinition {
    /// Primary audio asset and timing source for the generator.
    pub asset_a: AssetReference,
    /// Optional second asset reserved for spectral morphing.
    #[serde(default)]
    pub asset_b: Option<AssetReference>,
    /// MIDI note represented by the primary source asset.
    pub root_note: u8,
    /// Allowed FFT size used for STFT analysis and resynthesis.
    pub fft_size: u16,
    /// Initial normalized source position.
    pub position: f32,
    /// Initial source scan freeze amount.
    pub freeze: f32,
    /// Initial temporal magnitude blur in seconds.
    pub blur_seconds: f32,
    /// Initial frequency translation in hertz.
    pub shift_hz: f32,
    /// Initial morph amount between the two source assets.
    pub morph: f32,
    /// Phase behavior at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
}

/// Four-operator audio-rate modulation settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorModulationDefinition {
    /// Audio-rate interaction mode applied to every operator connection.
    pub mode: OperatorModulationMode,
    /// Fixed algorithm describing the operator topology.
    pub algorithm: OperatorAlgorithm,
    /// Exactly four operators in user-facing order from one to four.
    pub operators: Vec<OperatorDefinition>,
    /// Phase behavior of the operator phases at Note On.
    #[serde(default)]
    pub phase_mode: PhaseMode,
    /// Optional operator-engine unison configuration.
    #[serde(default)]
    pub unison: Option<UnisonDefinition>,
    /// Oversampling factor applied to the operator engine.
    #[serde(default = "default_oversampling_2x")]
    pub oversampling: OversamplingModeDefinition,
}

/// Audio-rate interaction mode used by an operator modulation generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorModulationMode {
    /// Add a modulator signal to the carrier read phase.
    Phase,
    /// Add a modulator signal to the carrier instantaneous frequency ratio.
    Frequency,
    /// Apply a unipolar modulator multiplier to the carrier amplitude.
    Amplitude,
    /// Crossfade the carrier with its bipolar modulator product.
    Ring,
}

/// Fixed operator connection algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorAlgorithm {
    /// Operator 4 modulates 3, then 2, then carrier 1.
    #[serde(rename = "stack_4")]
    Stack4,
    /// Stack 4-3-2 with carriers 1 and 2.
    #[serde(rename = "stack_3_plus_carrier")]
    Stack3PlusCarrier,
    /// Independent stacks 2-1 and 4-3.
    TwoStacks,
    /// Operator 4 branches to 2 and 3, which both modulate carrier 1.
    ForkToCarrier,
    /// Operators 3 and 4 modulate carrier 1 while carrier 2 is parallel.
    TwoModulatorsPlusCarrier,
    /// Operators 2, 3, and 4 all modulate carrier 1.
    ThreeModulators,
    /// Operator 4 independently modulates carriers 1, 2, and 3.
    SharedModulator,
    /// Four independent carriers are summed.
    Parallel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OperatorTopology {
    pub(crate) evaluation_order: [u8; 4],
    pub(crate) incoming_masks: [u8; 4],
    pub(crate) carrier_mask: u8,
}

impl OperatorAlgorithm {
    pub(crate) const fn topology(self) -> OperatorTopology {
        match self {
            Self::Stack4 => OperatorTopology {
                evaluation_order: [3, 2, 1, 0],
                incoming_masks: [0b0010, 0b0100, 0b1000, 0],
                carrier_mask: 0b0001,
            },
            Self::Stack3PlusCarrier => OperatorTopology {
                evaluation_order: [3, 2, 1, 0],
                incoming_masks: [0, 0b0100, 0b1000, 0],
                carrier_mask: 0b0011,
            },
            Self::TwoStacks => OperatorTopology {
                evaluation_order: [1, 3, 0, 2],
                incoming_masks: [0b0010, 0, 0b1000, 0],
                carrier_mask: 0b0101,
            },
            Self::ForkToCarrier => OperatorTopology {
                evaluation_order: [3, 1, 2, 0],
                incoming_masks: [0b0110, 0b1000, 0b1000, 0],
                carrier_mask: 0b0001,
            },
            Self::TwoModulatorsPlusCarrier => OperatorTopology {
                evaluation_order: [2, 3, 0, 1],
                incoming_masks: [0b1100, 0, 0, 0],
                carrier_mask: 0b0011,
            },
            Self::ThreeModulators => OperatorTopology {
                evaluation_order: [1, 2, 3, 0],
                incoming_masks: [0b1110, 0, 0, 0],
                carrier_mask: 0b0001,
            },
            Self::SharedModulator => OperatorTopology {
                evaluation_order: [3, 0, 1, 2],
                incoming_masks: [0b1000, 0b1000, 0b1000, 0],
                carrier_mask: 0b0111,
            },
            Self::Parallel => OperatorTopology {
                evaluation_order: [0, 1, 2, 3],
                incoming_masks: [0, 0, 0, 0],
                carrier_mask: 0b1111,
            },
        }
    }
}

/// One sine operator in a modulation generator.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorDefinition {
    /// Frequency multiplier relative to the played note.
    pub ratio: f32,
    /// Frequency offset after the ratio, in cents.
    pub detune_cents: f32,
    /// Carrier output level.
    pub level: f32,
    /// Mode-dependent modulation depth.
    pub modulation_amount: f32,
    /// One-sample self-feedback amount.
    pub feedback: f32,
    /// Initial operator phase in the inclusive zero-to-one range.
    pub phase: f32,
    /// Operator-local amplitude envelope.
    pub envelope: AdsrDefinition,
}

/// A single mapped sample region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleZoneDefinition {
    /// Stable identifier within the Sample Generator.
    pub id: String,
    /// Referenced audio asset.
    pub asset: AssetReference,
    /// MIDI note represented by the source recording.
    pub root_note: u8,
    /// Whether MIDI note changes alter the sample playback pitch.
    #[serde(
        default = "sample_pitch_tracking_default",
        skip_serializing_if = "is_true"
    )]
    pub pitch_tracking: bool,
    /// Additional zone gain in decibels.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gain_db: f32,
    /// Lowest MIDI note accepted by the zone.
    pub key_min: u8,
    /// Highest MIDI note accepted by the zone.
    pub key_max: u8,
    /// Lowest MIDI velocity accepted by the zone.
    pub velocity_min: u8,
    /// Highest MIDI velocity accepted by the zone.
    pub velocity_max: u8,
    /// Optional deterministic Round Robin group.
    pub round_robin_group: Option<String>,
    /// Region and playback behavior.
    pub playback: SampleZonePlaybackDefinition,
}

const fn sample_pitch_tracking_default() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip predicates receive a reference.
fn is_true(value: &bool) -> bool {
    *value
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip predicates receive a reference.
fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

/// Playback region owned by one Sample Zone.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleZonePlaybackDefinition {
    /// Region selected from the prepared asset.
    pub region: SampleRegionDefinition,
    /// Cursor direction through the region.
    pub direction: SamplePlaybackDirection,
    /// Optional loop inside the region.
    #[serde(rename = "loop")]
    pub r#loop: Option<SampleLoopDefinition>,
    /// Time behavior applied after the region and direction are resolved.
    pub time: SampleTimeDefinition,
}

/// Region boundaries expressed in source seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleRegionDefinition {
    /// Inclusive region start in source seconds.
    pub start_seconds: f32,
    /// Optional exclusive region end in source seconds.
    pub end_seconds: Option<f32>,
}

/// Sample cursor direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplePlaybackDirection {
    /// Read from region start toward region end.
    Forward,
    /// Read from region end toward region start.
    Reverse,
}

/// Loop boundaries and crossfade expressed in source seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleLoopDefinition {
    /// Inclusive loop start in source seconds.
    pub start_seconds: f32,
    /// Exclusive loop end in source seconds.
    pub end_seconds: f32,
    /// Constant-power crossfade duration in seconds.
    pub crossfade_seconds: f32,
}

/// Material-specific analysis window preset for Signalsmith Stretch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleStretchPreset {
    /// Balanced 120 ms block / 30 ms interval.
    #[default]
    Default,
    /// Short 40 ms block / 10 ms interval for transients and drums.
    Percussive,
    /// Long 240 ms block / 60 ms interval for sustained harmonic material.
    Pad,
}

impl SampleStretchPreset {
    /// Return the stable preset index used by the prepared latency table.
    #[must_use]
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Default => 0,
            Self::Percussive => 1,
            Self::Pad => 2,
        }
    }
}

/// Shared formant and spectral controls for stretch modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleStretchOptions {
    /// Analysis window preset used by the stretch backend.
    #[serde(default)]
    pub preset: SampleStretchPreset,
    /// Formant shift in semitones.
    #[serde(default)]
    pub formant_semitones: f32,
    /// Whether the formant shift follows the pitch shift.
    #[serde(default)]
    pub formant_compensate_pitch: bool,
    /// Formant base frequency in hertz, or zero for automatic detection.
    #[serde(default)]
    pub formant_base_hz: f32,
    /// Upper frequency of the tonal detection band in hertz, or zero to disable.
    #[serde(default)]
    pub tonality_limit_hz: f32,
}

impl SampleTimeDefinition {
    /// Return the shared stretch controls for stretched modes.
    #[must_use]
    pub const fn stretch_options(self) -> Option<SampleStretchOptions> {
        match self {
            Self::Resample => None,
            Self::FixedStretch { stretch, .. } | Self::TempoSync { stretch, .. } => Some(stretch),
        }
    }
}

/// Time behavior for a Sample Zone.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum SampleTimeDefinition {
    /// Couple pitch and duration through ordinary resampling.
    Resample,
    /// Keep pitch independent from duration using a fixed duration ratio.
    FixedStretch {
        /// Output duration divided by source duration, in the inclusive 0.5..=2.0 range.
        ratio: f32,
        /// Shared formant and spectral controls.
        #[serde(default)]
        stretch: SampleStretchOptions,
    },
    /// Derive the duration ratio from the source and process tempos.
    TempoSync {
        /// Tempo embedded in the source asset, in beats per minute.
        source_bpm: f32,
        /// Shared formant and spectral controls.
        #[serde(default)]
        stretch: SampleStretchOptions,
    },
}

/// A source file referenced by a Definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetReference {
    /// Relative or absolute path to the asset.
    pub path: String,
    /// Optional SHA-256 digest of the file bytes.
    #[serde(default)]
    pub sha256: Option<String>,
}

/// Supported sample interpolation modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleInterpolation {
    /// Four-point cubic interpolation.
    Cubic,
}

/// Oscillator waveforms exposed by Sonalloy, independent of `DaisySP` names.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OscillatorWaveform {
    /// Sinusoidal oscillator.
    Sine,
    /// Band-limited saw oscillator.
    Saw,
    /// Band-limited square oscillator with a fixed 50% duty cycle.
    Square,
    /// Band-limited triangle oscillator.
    Triangle,
    /// Band-limited square oscillator with a dynamic duty cycle.
    Pulse {
        /// Initial pulse width in the inclusive 0.05-to-0.95 range.
        pulse_width: f32,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OscillatorWaveformType {
    Sine,
    Saw,
    Square,
    Triangle,
    Pulse,
}

#[derive(Debug, Clone, Copy, Default)]
enum PulseWidthField {
    #[default]
    Absent,
    Null,
    Value(f32),
}

impl<'de> Deserialize<'de> for PulseWidthField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(match Option::<f32>::deserialize(deserializer)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OscillatorWaveformObject {
    #[serde(rename = "type")]
    kind: OscillatorWaveformType,
    #[serde(default)]
    pulse_width: PulseWidthField,
}

impl<'de> Deserialize<'de> for OscillatorWaveform {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde::de::Error as _;

        let object = OscillatorWaveformObject::deserialize(deserializer)?;
        match (object.kind, object.pulse_width) {
            (OscillatorWaveformType::Sine, PulseWidthField::Absent) => Ok(Self::Sine),
            (OscillatorWaveformType::Saw, PulseWidthField::Absent) => Ok(Self::Saw),
            (OscillatorWaveformType::Square, PulseWidthField::Absent) => Ok(Self::Square),
            (OscillatorWaveformType::Triangle, PulseWidthField::Absent) => Ok(Self::Triangle),
            (OscillatorWaveformType::Pulse, PulseWidthField::Value(pulse_width)) => {
                Ok(Self::Pulse { pulse_width })
            }
            (OscillatorWaveformType::Pulse, PulseWidthField::Absent | PulseWidthField::Null) => {
                Err(D::Error::missing_field("pulse_width"))
            }
            (_, PulseWidthField::Null | PulseWidthField::Value(_)) => Err(D::Error::custom(
                "pulse_width is only valid for the pulse waveform",
            )),
        }
    }
}

/// Noise colors exposed by the Definition model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseColor {
    /// Equal-energy white noise.
    White,
    /// Voss-McCartney pink noise.
    Pink,
    /// Leaky-integrated brown noise.
    Brown,
}

/// ADSR envelope values in seconds and normalized amplitude.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdsrDefinition {
    /// Attack duration in seconds.
    pub attack_seconds: f32,
    /// Decay duration in seconds.
    pub decay_seconds: f32,
    /// Sustain amplitude.
    pub sustain_level: f32,
    /// Release duration in seconds.
    pub release_seconds: f32,
    /// Attack segment shape.
    #[serde(default = "default_adsr_attack_curve")]
    pub attack_curve: AdsrCurve,
    /// Decay segment shape.
    #[serde(default = "default_adsr_exponential_curve")]
    pub decay_curve: AdsrCurve,
    /// Release segment shape.
    #[serde(default = "default_adsr_exponential_curve")]
    pub release_curve: AdsrCurve,
    /// Decay depth of logarithmic and exponential curves in decibels.
    #[serde(default = "default_adsr_decay_depth_db")]
    pub decay_depth_db: f32,
    /// Whether zero-duration attack and release use the declick floor.
    #[serde(default = "default_adsr_declick")]
    pub declick: bool,
}

pub(crate) const fn default_adsr_attack_curve() -> AdsrCurve {
    AdsrCurve::Logarithmic
}

pub(crate) const fn default_adsr_exponential_curve() -> AdsrCurve {
    AdsrCurve::Exponential
}

pub(crate) const fn default_adsr_decay_depth_db() -> f32 {
    60.0
}

pub(crate) const fn default_adsr_declick() -> bool {
    true
}

#[allow(clippy::too_many_lines)]
pub(super) fn validate_sample(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    sample: &SampleDefinition,
    trigger_event: LayerTriggerEvent,
) {
    let sample_path = format!("{path}.generator.sample");
    if sample.note_off_behavior == SampleNoteOffBehavior::Ignore
        && trigger_event != LayerTriggerEvent::NoteOn
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::DefinitionError,
                "sample note_off_behavior ignore requires a note_on layer trigger",
            )
            .with_path(format!("{sample_path}.note_off_behavior")),
        );
    }
    if let Some(normalize) = &sample.normalize {
        validate_range(
            diagnostics,
            format!("{sample_path}.normalize.target_db"),
            normalize.target_db,
            -60.0..=0.0,
            "normalization target_db must be finite and between -60 and 0 dBFS",
        );
    }
    if sample.zones.is_empty() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::RequiredFieldMissing,
                "sample zones must contain at least one zone",
            )
            .with_path(format!("{sample_path}.zones")),
        );
        return;
    }
    if sample.zones.len() > 256 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "sample zones must contain at most 256 zones",
            )
            .with_path(format!("{sample_path}.zones")),
        );
    }

    let mut ids = HashSet::new();
    let mut groups = HashMap::<String, (u8, u8, u8, u8)>::new();
    for (index, zone) in sample.zones.iter().enumerate() {
        let zone_path = format!("{sample_path}.zones[{index}]");
        if !is_component_id(&zone.id) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ParameterIdInvalid,
                    "sample zone id must use component id syntax",
                )
                .with_path(format!("{zone_path}.id")),
            );
        }
        if !ids.insert(&zone.id) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::IdDuplicated,
                    "sample zone id must be unique within the generator",
                )
                .with_path(format!("{zone_path}.id")),
            );
        }
        validate_asset_reference(diagnostics, &zone_path, &zone.asset);
        validate_range(
            diagnostics,
            format!("{zone_path}.gain_db"),
            zone.gain_db,
            -60.0..=12.0,
            "sample zone gain_db must be finite and between -60 and 12 dB",
        );
        if zone.root_note > 127 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone root note must be between 0 and 127",
                )
                .with_path(format!("{zone_path}.root_note")),
            );
        }
        if zone.key_min > 127 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone key range must be between 0 and 127",
                )
                .with_path(format!("{zone_path}.key_min")),
            );
        }
        if zone.key_max > 127 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone key range must be between 0 and 127",
                )
                .with_path(format!("{zone_path}.key_max")),
            );
        }
        if zone.key_min > zone.key_max {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone key range must be ordered",
                )
                .with_path(format!("{zone_path}.key_min")),
            );
        }
        if zone.velocity_min == 0 || zone.velocity_min > 127 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone velocity range must be between 1 and 127",
                )
                .with_path(format!("{zone_path}.velocity_min")),
            );
        }
        if zone.velocity_max > 127 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone velocity range must be between 1 and 127",
                )
                .with_path(format!("{zone_path}.velocity_max")),
            );
        }
        if zone.velocity_min > zone.velocity_max {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::LayerRangeInvalid,
                    "sample zone velocity range must be ordered",
                )
                .with_path(format!("{zone_path}.velocity_min")),
            );
        }
        validate_sample_playback_definition(diagnostics, &zone_path, zone.playback);
        if sample.note_off_behavior == SampleNoteOffBehavior::Ignore
            && zone.playback.r#loop.is_some()
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sample note_off_behavior ignore requires zones without loops",
                )
                .with_path(format!("{zone_path}.playback.loop")),
            );
        }
        if let Some(group) = &zone.round_robin_group {
            if !is_component_id(group) {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ParameterIdInvalid,
                        "round robin group must use component id syntax",
                    )
                    .with_path(format!("{zone_path}.round_robin_group")),
                );
            }
            let ranges = (
                zone.key_min,
                zone.key_max,
                zone.velocity_min,
                zone.velocity_max,
            );
            if let Some(previous) = groups.insert(group.clone(), ranges) {
                if previous != ranges {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DefinitionError,
                            "round robin group members must share key and velocity ranges",
                        )
                        .with_path(format!("{zone_path}.round_robin_group")),
                    );
                }
            }
        }
    }

    if let Some(normalize) = &sample.normalize {
        match normalize.scope {
            SampleNormalizationScope::Zone => {
                if normalize.reference_zone.is_some() {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DefinitionError,
                            "reference_zone is only valid when normalization scope is layer",
                        )
                        .with_path(format!("{sample_path}.normalize.reference_zone")),
                    );
                }
            }
            SampleNormalizationScope::Layer => {
                let reference_path = format!("{sample_path}.normalize.reference_zone");
                match normalize.reference_zone.as_deref() {
                    Some(reference_zone)
                        if sample
                            .zones
                            .iter()
                            .filter(|zone| zone.id == reference_zone)
                            .count()
                            == 1 => {}
                    _ => diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DefinitionError,
                            "layer normalization requires a reference_zone that identifies one zone",
                        )
                        .with_path(reference_path),
                    ),
                }
            }
        }
    }

    for (left_index, left) in sample.zones.iter().enumerate() {
        for (right_index, right) in sample.zones.iter().enumerate().skip(left_index + 1) {
            let key_overlap = left.key_min <= right.key_max && right.key_min <= left.key_max;
            let velocity_overlap =
                left.velocity_min <= right.velocity_max && right.velocity_min <= left.velocity_max;
            if !key_overlap || !velocity_overlap {
                continue;
            }
            let allowed = left.round_robin_group.is_some()
                && left.round_robin_group == right.round_robin_group
                && left.key_min == right.key_min
                && left.key_max == right.key_max
                && left.velocity_min == right.velocity_min
                && left.velocity_max == right.velocity_max;
            if !allowed {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::DefinitionError,
                        "overlapping sample zones require one matching round robin group and identical ranges",
                    )
                    .with_path(format!("{sample_path}.zones[{right_index}].id")),
                );
            }
        }
    }
}

fn validate_asset_reference(diagnostics: &mut Vec<Diagnostic>, path: &str, asset: &AssetReference) {
    validate_asset_reference_at(diagnostics, &format!("{path}.asset"), asset);
}

fn validate_asset_reference_at(
    diagnostics: &mut Vec<Diagnostic>,
    asset_path: &str,
    asset: &AssetReference,
) {
    if asset.path.trim().is_empty() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::RequiredFieldMissing,
                "asset path must not be empty",
            )
            .with_path(format!("{asset_path}.path")),
        );
    }
    if let Some(hash) = &asset.sha256 {
        let valid = hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !valid {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ValueOutOfRange,
                    "asset sha256 must be 64 hexadecimal characters",
                )
                .with_path(format!("{asset_path}.sha256")),
            );
        }
    }
}

pub(super) fn validate_granular(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    granular: &GranularDefinition,
) {
    let granular_path = format!("{path}.generator.granular");
    validate_asset_reference(diagnostics, &granular_path, &granular.asset);
    validate_range(
        diagnostics,
        format!("{granular_path}.root_note"),
        f32::from(granular.root_note),
        0.0..=127.0,
        "granular root_note must be between 0 and 127",
    );
    validate_granular_seconds(
        diagnostics,
        &granular_path,
        "region.start_seconds",
        granular.region.start_seconds,
    );
    if let Some(end_seconds) = granular.region.end_seconds {
        validate_granular_seconds(
            diagnostics,
            &granular_path,
            "region.end_seconds",
            end_seconds,
        );
        if granular.region.start_seconds.is_finite()
            && end_seconds.is_finite()
            && end_seconds <= granular.region.start_seconds
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::InvalidGrainRegion,
                    "granular region end must be greater than start",
                )
                .with_path(format!("{granular_path}.region.end_seconds")),
            );
        }
    }
    validate_granular_range(
        diagnostics,
        format!("{granular_path}.position"),
        granular.position,
        GRANULAR_POSITION.min..=GRANULAR_POSITION.max,
        "granular position must be finite and between 0 and 1",
    );
    validate_granular_range(
        diagnostics,
        format!("{granular_path}.grain_size"),
        granular.grain_size,
        GRAIN_SIZE.min..=GRAIN_SIZE.max,
        "granular grain_size must be finite and between 0.005 and 0.5 seconds",
    );
    validate_granular_range(
        diagnostics,
        format!("{granular_path}.density"),
        granular.density,
        GRAIN_DENSITY.min..=GRAIN_DENSITY.max,
        "granular density must be finite and between 1 and 100 grains per second",
    );
    super::validate_pitch_ratio(
        diagnostics,
        format!("{granular_path}.pitch"),
        granular.pitch,
    );
    validate_granular_range(
        diagnostics,
        format!("{granular_path}.randomness"),
        granular.randomness,
        GRAIN_RANDOMNESS.min..=GRAIN_RANDOMNESS.max,
        "granular randomness must be finite and between 0 and 1",
    );
    validate_granular_range(
        diagnostics,
        format!("{granular_path}.pan_spread"),
        granular.pan_spread,
        GRAIN_PAN_SPREAD.min..=GRAIN_PAN_SPREAD.max,
        "granular pan_spread must be finite and between 0 and 1",
    );
}

fn validate_granular_seconds(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    field: &str,
    value: f32,
) {
    if !value.is_finite() || value < 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::InvalidGrainRegion,
                "granular region time must be finite and non-negative",
            )
            .with_path(format!("{path}.{field}")),
        );
    }
}

fn validate_granular_range(
    diagnostics: &mut Vec<Diagnostic>,
    path: String,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    message: &str,
) {
    if !value.is_finite() || !range.contains(&value) {
        diagnostics.push(
            Diagnostic::error(DiagnosticCode::InvalidGrainParameter, message).with_path(path),
        );
    }
}

pub(super) fn validate_wave_sequence(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    sequence: &WaveSequenceDefinition,
) {
    let sequence_path = format!("{path}.generator.wave_sequence");
    if !(1..=128).contains(&sequence.steps.len()) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::InvalidSequence,
                "wave sequence steps must contain between 1 and 128 steps",
            )
            .with_path(format!("{sequence_path}.steps")),
        );
    }
    validate_range(
        diagnostics,
        format!("{sequence_path}.root_note"),
        f32::from(sequence.root_note),
        0.0..=127.0,
        "wave sequence root_note must be between 0 and 127",
    );
    validate_range(
        diagnostics,
        format!("{sequence_path}.crossfade"),
        sequence.crossfade,
        0.0..=0.5,
        "wave sequence crossfade must be finite and between 0 and 0.5",
    );
    let mut ids = HashSet::new();
    for (index, step) in sequence.steps.iter().enumerate() {
        let step_path = format!("{sequence_path}.steps[{index}]");
        if !is_component_id(&step.id) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ParameterIdInvalid,
                    "wave sequence step id must use component id syntax",
                )
                .with_path(format!("{step_path}.id")),
            );
        }
        if !ids.insert(&step.id) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::IdDuplicated,
                    "wave sequence step id must be unique",
                )
                .with_path(format!("{step_path}.id")),
            );
        }
        validate_asset_reference(diagnostics, &step_path, &step.asset);
        validate_sequence_region(diagnostics, &step_path, step.region);
        validate_sequence_duration(diagnostics, &step_path, step.duration);
        validate_range(
            diagnostics,
            format!("{step_path}.gain_db"),
            step.gain_db,
            -60.0..=12.0,
            "wave sequence step gain_db must be finite and between -60 and 12 dB",
        );
        super::validate_pitch_ratio(
            diagnostics,
            format!("{step_path}.pitch_cents"),
            step.pitch_cents,
        );
    }
}

fn validate_sequence_region(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    region: SampleRegionDefinition,
) {
    if !region.start_seconds.is_finite() || region.start_seconds < 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::InvalidSequence,
                "wave sequence region start must be finite and non-negative",
            )
            .with_path(format!("{path}.region.start_seconds")),
        );
    }
    if let Some(end_seconds) = region.end_seconds {
        if !end_seconds.is_finite() || end_seconds < 0.0 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::InvalidSequence,
                    "wave sequence region end must be finite and non-negative",
                )
                .with_path(format!("{path}.region.end_seconds")),
            );
        }
        if region.start_seconds.is_finite()
            && end_seconds.is_finite()
            && end_seconds <= region.start_seconds
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::InvalidSequence,
                    "wave sequence region end must be greater than start",
                )
                .with_path(format!("{path}.region.end_seconds")),
            );
        }
    }
}

fn validate_sequence_duration(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    duration: WaveSequenceDurationDefinition,
) {
    let (value, unit) = match duration {
        WaveSequenceDurationDefinition::Seconds { value } => (value, "seconds"),
        WaveSequenceDurationDefinition::Beats { value } => (value, "beats"),
    };
    if !value.is_finite() || value <= 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::InvalidStepDuration,
                format!("wave sequence {unit} duration must be finite and greater than zero"),
            )
            .with_path(format!("{path}.duration.value")),
        );
    }
}

fn validate_sample_playback_definition(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    playback: SampleZonePlaybackDefinition,
) {
    validate_sample_time_definition(diagnostics, path, playback);
    validate_sample_seconds(
        diagnostics,
        path,
        "region.start_seconds",
        playback.region.start_seconds,
    );
    if let Some(end_seconds) = playback.region.end_seconds {
        validate_sample_seconds(diagnostics, path, "region.end_seconds", end_seconds);
        if playback.region.start_seconds.is_finite()
            && end_seconds.is_finite()
            && end_seconds <= playback.region.start_seconds
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sample region end must be greater than start",
                )
                .with_path(format!("{path}.playback.region.end_seconds")),
            );
        }
    }
    if let Some(loop_definition) = playback.r#loop {
        validate_sample_seconds(
            diagnostics,
            path,
            "loop.start_seconds",
            loop_definition.start_seconds,
        );
        validate_sample_seconds(
            diagnostics,
            path,
            "loop.end_seconds",
            loop_definition.end_seconds,
        );
        validate_sample_seconds(
            diagnostics,
            path,
            "loop.crossfade_seconds",
            loop_definition.crossfade_seconds,
        );
        if loop_definition.start_seconds.is_finite()
            && playback.region.start_seconds.is_finite()
            && loop_definition.start_seconds < playback.region.start_seconds
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sample loop start must be inside the playback region",
                )
                .with_path(format!("{path}.playback.loop.start_seconds")),
            );
        }
        if loop_definition.end_seconds.is_finite()
            && loop_definition.start_seconds.is_finite()
            && loop_definition.end_seconds <= loop_definition.start_seconds
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sample loop end must be greater than loop start",
                )
                .with_path(format!("{path}.playback.loop.end_seconds")),
            );
        }
        if let Some(end_seconds) = playback.region.end_seconds {
            if loop_definition.end_seconds.is_finite()
                && end_seconds.is_finite()
                && loop_definition.end_seconds > end_seconds
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::DefinitionError,
                        "sample loop end must be inside the playback region",
                    )
                    .with_path(format!("{path}.playback.loop.end_seconds")),
                );
            }
        }
        if loop_definition.crossfade_seconds.is_finite()
            && loop_definition.start_seconds.is_finite()
            && loop_definition.end_seconds.is_finite()
            && loop_definition.crossfade_seconds
                > (loop_definition.end_seconds - loop_definition.start_seconds) * 0.5
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sample loop crossfade must not exceed half the loop length",
                )
                .with_path(format!("{path}.playback.loop.crossfade_seconds")),
            );
        }
    }
}

fn validate_sample_time_definition(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    playback: SampleZonePlaybackDefinition,
) {
    match playback.time {
        SampleTimeDefinition::Resample => {}
        SampleTimeDefinition::FixedStretch { ratio, stretch } => {
            if !ratio.is_finite() || !(0.5..=2.0).contains(&ratio) {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::InvalidStretchRatio,
                        "sample fixed stretch ratio must be finite and between 0.5 and 2.0",
                    )
                    .with_path(format!("{path}.playback.time.ratio")),
                );
            }
            validate_stretch_options(diagnostics, path, stretch);
            reject_reverse_stretch(diagnostics, path, playback.direction);
        }
        SampleTimeDefinition::TempoSync {
            source_bpm,
            stretch,
        } => {
            if !source_bpm.is_finite() || source_bpm <= 0.0 {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::InvalidSourceTempo,
                        "sample source_bpm must be finite and greater than zero",
                    )
                    .with_path(format!("{path}.playback.time.source_bpm")),
                );
            }
            validate_stretch_options(diagnostics, path, stretch);
            reject_reverse_stretch(diagnostics, path, playback.direction);
        }
    }
}

fn validate_stretch_options(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    options: SampleStretchOptions,
) {
    validate_range(
        diagnostics,
        format!("{path}.playback.time.stretch.formant_semitones"),
        options.formant_semitones,
        STRETCH_FORMANT_SEMITONES_MIN..=STRETCH_FORMANT_SEMITONES_MAX,
        "sample stretch formant_semitones must be finite and between -24 and 24",
    );
    if options.formant_base_hz != 0.0
        && (!options.formant_base_hz.is_finite()
            || !(STRETCH_FORMANT_BASE_HZ_MIN..=STRETCH_FORMANT_BASE_HZ_MAX)
                .contains(&options.formant_base_hz))
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "sample stretch formant_base_hz must be zero or between 20 and 4000 Hz",
            )
            .with_path(format!("{path}.playback.time.stretch.formant_base_hz")),
        );
    }
    if options.tonality_limit_hz != 0.0
        && (!options.tonality_limit_hz.is_finite()
            || !(STRETCH_TONALITY_LIMIT_HZ_MIN..=STRETCH_TONALITY_LIMIT_HZ_MAX)
                .contains(&options.tonality_limit_hz))
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "sample stretch tonality_limit_hz must be zero or between 200 and 20000 Hz",
            )
            .with_path(format!("{path}.playback.time.stretch.tonality_limit_hz")),
        );
    }
}

fn reject_reverse_stretch(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    direction: SamplePlaybackDirection,
) {
    if direction == SamplePlaybackDirection::Reverse {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::UnsupportedPlaybackCombination,
                "reverse sample playback cannot use time stretch",
            )
            .with_path(format!("{path}.playback")),
        );
    }
}

fn validate_sample_seconds(diagnostics: &mut Vec<Diagnostic>, path: &str, field: &str, value: f32) {
    if !value.is_finite() || value < 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "sample playback time must be finite and non-negative",
            )
            .with_path(format!("{path}.playback.{field}")),
        );
    }
}

pub(super) fn validate_oscillator(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    oscillator: &OscillatorDefinition,
) {
    validate_range(
        diagnostics,
        format!("{path}.generator.oscillator.phase"),
        oscillator.phase,
        0.0..=1.0,
        "oscillator phase must be finite and between 0 and 1",
    );
    if let OscillatorWaveform::Pulse { pulse_width } = oscillator.waveform {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.waveform.pulse_width"),
            pulse_width,
            PULSE_WIDTH.min..=PULSE_WIDTH.max,
            "pulse_width must be finite and between 0.05 and 0.95",
        );
    }
    if let Some(hard_sync) = oscillator.hard_sync {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.hard_sync.ratio"),
            hard_sync.ratio,
            SYNC_RATIO.min..=SYNC_RATIO.max,
            "hard sync ratio must be finite and between 1 and 16",
        );
        if oscillator.waveform == OscillatorWaveform::Sine {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "sine waveform cannot use hard sync",
                )
                .with_path(format!("{path}.generator.oscillator.hard_sync")),
            );
        }
    }
    if let Some(waveshaping) = oscillator.waveshaping {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.waveshaping.amount"),
            waveshaping.amount,
            WAVESHAPE.min..=WAVESHAPE.max,
            "waveshaping amount must be finite and between 0 and 1",
        );
    }
    validate_oscillator_extensions(diagnostics, path, oscillator);
    if let Some(unison) = oscillator.unison {
        validate_unison(
            diagnostics,
            &format!("{path}.generator.oscillator.unison"),
            unison,
        );
    }
}

fn validate_oscillator_extensions(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    oscillator: &OscillatorDefinition,
) {
    if let Some(phase_distortion) = oscillator.phase_distortion {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.phase_distortion.amount"),
            phase_distortion.amount,
            PHASE_DISTORTION.min..=PHASE_DISTORTION.max,
            "phase distortion amount must be finite and between 0 and 1",
        );
        if oscillator.waveform != OscillatorWaveform::Sine {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "phase distortion requires a sine waveform",
                )
                .with_path(format!("{path}.generator.oscillator.phase_distortion")),
            );
        }
        if oscillator.hard_sync.is_some() {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "phase distortion cannot be combined with hard sync",
                )
                .with_path(format!("{path}.generator.oscillator.phase_distortion")),
            );
        }
    }
    if let Some(wavefold) = oscillator.wavefold {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.wavefold.amount"),
            wavefold.amount,
            WAVEFOLD.min..=WAVEFOLD.max,
            "wavefold amount must be finite and between 0 and 1",
        );
    }
    if let Some(feedback) = oscillator.feedback {
        validate_range(
            diagnostics,
            format!("{path}.generator.oscillator.feedback.amount"),
            feedback.amount,
            OSCILLATOR_FEEDBACK.min..=OSCILLATOR_FEEDBACK.max,
            "oscillator feedback amount must be finite and between 0 and 1",
        );
        if oscillator.waveform != OscillatorWaveform::Sine {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "oscillator feedback requires a sine waveform",
                )
                .with_path(format!("{path}.generator.oscillator.feedback")),
            );
        }
        if oscillator.hard_sync.is_some() {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "oscillator feedback cannot be combined with hard sync",
                )
                .with_path(format!("{path}.generator.oscillator.feedback")),
            );
        }
    }
}

pub(super) fn validate_wavetable(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    wavetable: &WavetableDefinition,
) {
    let wavetable_path = format!("{path}.generator.wavetable");
    let frame_length = usize::from(wavetable.frame_length);
    if !(64..=4096).contains(&frame_length) || !frame_length.is_power_of_two() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "wavetable frame_length must be a power of two between 64 and 4096",
            )
            .with_path(format!("{wavetable_path}.frame_length")),
        );
    }
    validate_range(
        diagnostics,
        format!("{wavetable_path}.position"),
        wavetable.position,
        WAVETABLE_POSITION.min..=WAVETABLE_POSITION.max,
        "wavetable position must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{wavetable_path}.phase"),
        wavetable.phase,
        0.0..=1.0,
        "wavetable phase must be finite and between 0 and 1",
    );
    validate_asset_reference(diagnostics, &wavetable_path, &wavetable.asset);
    if let Some(unison) = wavetable.unison {
        validate_unison(diagnostics, &format!("{wavetable_path}.unison"), unison);
    }
}

pub(super) fn validate_spectral(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    spectral: &SpectralDefinition,
) {
    let spectral_path = format!("{path}.generator.spectral");
    validate_asset_reference_at(
        diagnostics,
        &format!("{spectral_path}.asset_a"),
        &spectral.asset_a,
    );
    if let Some(asset_b) = &spectral.asset_b {
        validate_asset_reference_at(diagnostics, &format!("{spectral_path}.asset_b"), asset_b);
    }
    validate_range(
        diagnostics,
        format!("{spectral_path}.root_note"),
        f32::from(spectral.root_note),
        0.0..=127.0,
        "spectral root_note must be between 0 and 127",
    );
    validate_range(
        diagnostics,
        format!("{spectral_path}.position"),
        spectral.position,
        SPECTRAL_POSITION.min..=SPECTRAL_POSITION.max,
        "spectral position must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{spectral_path}.freeze"),
        spectral.freeze,
        SPECTRAL_FREEZE.min..=SPECTRAL_FREEZE.max,
        "spectral freeze must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{spectral_path}.blur_seconds"),
        spectral.blur_seconds,
        SPECTRAL_BLUR.min..=SPECTRAL_BLUR.max,
        "spectral blur_seconds must be finite and between 0 and 1 second",
    );
    validate_range(
        diagnostics,
        format!("{spectral_path}.shift_hz"),
        spectral.shift_hz,
        SPECTRAL_SHIFT.min..=SPECTRAL_SHIFT.max,
        "spectral shift_hz must be finite and between -12000 and 12000 Hz",
    );
    validate_range(
        diagnostics,
        format!("{spectral_path}.morph"),
        spectral.morph,
        SPECTRAL_MORPH.min..=SPECTRAL_MORPH.max,
        "spectral morph must be finite and between 0 and 1",
    );
    if spectral.asset_b.is_none() && spectral.morph != 0.0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::DefinitionError,
                "spectral morph requires asset_b",
            )
            .with_path(format!("{spectral_path}.morph")),
        );
    }
    if !matches!(spectral.fft_size, 1024 | 2048 | 4096) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "spectral fft_size must be 1024, 2048, or 4096",
            )
            .with_path(format!("{spectral_path}.fft_size")),
        );
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn validate_operator_modulation(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    operator_modulation: &OperatorModulationDefinition,
) {
    let operator_path = format!("{path}.generator.operator_modulation");
    if operator_modulation.operators.len() != 4 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "operator_modulation operators must contain exactly four operators",
            )
            .with_path(format!("{operator_path}.operators")),
        );
    }

    let topology = operator_modulation.algorithm.topology();
    let (amount_range, amount_message) = match operator_modulation.mode {
        OperatorModulationMode::Phase | OperatorModulationMode::Frequency => (
            OPERATOR_PHASE_FREQUENCY_AMOUNT_MIN..=OPERATOR_PHASE_FREQUENCY_AMOUNT_MAX,
            range_message(
                "modulation_amount",
                OPERATOR_PHASE_FREQUENCY_AMOUNT_MIN,
                OPERATOR_PHASE_FREQUENCY_AMOUNT_MAX,
            ),
        ),
        OperatorModulationMode::Amplitude | OperatorModulationMode::Ring => (
            OPERATOR_AM_RING_AMOUNT_MIN..=OPERATOR_AM_RING_AMOUNT_MAX,
            range_message(
                "modulation_amount",
                OPERATOR_AM_RING_AMOUNT_MIN,
                OPERATOR_AM_RING_AMOUNT_MAX,
            ),
        ),
    };
    let ratio_message = range_message("operator ratio", OPERATOR_RATIO_MIN, OPERATOR_RATIO_MAX);
    let level_message = range_message("operator level", OPERATOR_LEVEL_MIN, OPERATOR_LEVEL_MAX);
    let feedback_message = range_message(
        "operator feedback",
        OPERATOR_FEEDBACK_MIN,
        OPERATOR_FEEDBACK_MAX,
    );
    let phase_message = range_message("operator phase", OPERATOR_PHASE_MIN, OPERATOR_PHASE_MAX);

    for (index, operator) in operator_modulation.operators.iter().enumerate() {
        let current_path = format!("{operator_path}.operators[{index}]");
        validate_range(
            diagnostics,
            format!("{current_path}.ratio"),
            operator.ratio,
            OPERATOR_RATIO_MIN..=OPERATOR_RATIO_MAX,
            &ratio_message,
        );
        super::validate_pitch_ratio(
            diagnostics,
            format!("{current_path}.detune_cents"),
            operator.detune_cents,
        );
        validate_range(
            diagnostics,
            format!("{current_path}.level"),
            operator.level,
            OPERATOR_LEVEL_MIN..=OPERATOR_LEVEL_MAX,
            &level_message,
        );
        validate_range(
            diagnostics,
            format!("{current_path}.modulation_amount"),
            operator.modulation_amount,
            amount_range.clone(),
            &amount_message,
        );
        validate_range(
            diagnostics,
            format!("{current_path}.feedback"),
            operator.feedback,
            OPERATOR_FEEDBACK_MIN..=OPERATOR_FEEDBACK_MAX,
            &feedback_message,
        );
        validate_range(
            diagnostics,
            format!("{current_path}.phase"),
            operator.phase,
            OPERATOR_PHASE_MIN..=OPERATOR_PHASE_MAX,
            &phase_message,
        );
        validate_adsr(diagnostics, &current_path, operator.envelope);

        if matches!(
            operator_modulation.mode,
            OperatorModulationMode::Amplitude | OperatorModulationMode::Ring
        ) && operator.feedback != 0.0
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "amplitude and ring modulation do not support operator feedback",
                )
                .with_path(format!("{current_path}.feedback")),
            );
        }
    }

    if operator_modulation.operators.len() == 4 {
        let carrier_indices = (0..4).filter(|index| topology.carrier_mask & (1_u8 << index) != 0);
        if carrier_indices
            .clone()
            .all(|index| operator_modulation.operators[index].level == 0.0)
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "at least one carrier operator must have a non-zero level",
                )
                .with_path(format!("{operator_path}.operators")),
            );
        }
        for (index, operator) in operator_modulation.operators.iter().enumerate() {
            let is_carrier = topology.carrier_mask & (1_u8 << index) != 0;
            if !is_carrier && operator.level != 0.0 {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::DefinitionError,
                        "non-carrier operator level must be zero",
                    )
                    .with_path(format!("{operator_path}.operators[{index}].level")),
                );
            }
            let has_output = topology
                .incoming_masks
                .iter()
                .any(|mask| mask & (1_u8 << index) != 0);
            if !has_output && operator.modulation_amount != 0.0 {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::DefinitionError,
                        "operator without an output connection must have zero modulation_amount",
                    )
                    .with_path(format!(
                        "{operator_path}.operators[{index}].modulation_amount"
                    )),
                );
            }
        }
    }

    if let Some(unison) = operator_modulation.unison {
        validate_unison(diagnostics, &format!("{operator_path}.unison"), unison);
        if unison.voices > 4 {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::GeneratorResourceLimitExceeded,
                    "operator modulation unison voices must not exceed 4",
                )
                .with_path(format!("{operator_path}.unison.voices")),
            );
        }
    }
}

fn validate_unison(diagnostics: &mut Vec<Diagnostic>, path: &str, unison: UnisonDefinition) {
    if !(2..=8).contains(&unison.voices) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "unison voices must be between 2 and 8",
            )
            .with_path(format!("{path}.voices")),
        );
    }
    validate_range(
        diagnostics,
        format!("{path}.detune_cents"),
        unison.detune_cents,
        0.0..=f32::MAX,
        "unison detune_cents must be finite and nonnegative",
    );
    super::validate_pitch_ratio(
        diagnostics,
        format!("{path}.detune_cents"),
        unison.detune_cents,
    );
    super::validate_pitch_ratio(
        diagnostics,
        format!("{path}.detune_cents"),
        -unison.detune_cents,
    );
    validate_range(
        diagnostics,
        format!("{path}.stereo_spread"),
        unison.stereo_spread,
        UNISON_SPREAD.min..=UNISON_SPREAD.max,
        "unison stereo_spread must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{path}.phase_spread"),
        unison.phase_spread,
        0.0..=1.0,
        "unison phase_spread must be finite and between 0 and 1",
    );
}

pub(super) fn validate_noise(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    noise: &NoiseDefinition,
) {
    validate_range(
        diagnostics,
        format!("{path}.generator.noise.stereo_correlation"),
        noise.stereo_correlation,
        NOISE_CORRELATION.min..=NOISE_CORRELATION.max,
        "stereo_correlation must be finite and between 0 and 1",
    );
}

fn validate_physical_exciter(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    exciter: PhysicalExciterDefinition,
) {
    match exciter {
        PhysicalExciterDefinition::Impulse => {}
        PhysicalExciterDefinition::NoiseBurst {
            duration_seconds,
            brightness,
            ..
        } => {
            validate_range(
                diagnostics,
                format!("{path}.duration_seconds"),
                duration_seconds,
                PHYSICAL_EXCITER_DURATION_SECONDS_MIN..=PHYSICAL_EXCITER_DURATION_SECONDS_MAX,
                "noise burst duration_seconds must be finite and between 0.0005 and 0.1 seconds",
            );
            validate_range(
                diagnostics,
                format!("{path}.brightness"),
                brightness,
                0.0..=1.0,
                "noise burst brightness must be finite and between 0 and 1",
            );
        }
        PhysicalExciterDefinition::Hammer {
            duration_seconds,
            brightness,
            asymmetry,
        } => {
            validate_range(
                diagnostics,
                format!("{path}.duration_seconds"),
                duration_seconds,
                HAMMER_DURATION_SECONDS_MIN..=HAMMER_DURATION_SECONDS_MAX,
                "hammer duration_seconds must be finite and between 0.0005 and 0.05 seconds",
            );
            validate_range(
                diagnostics,
                format!("{path}.brightness"),
                brightness,
                0.0..=1.0,
                "hammer brightness must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.asymmetry"),
                asymmetry,
                HAMMER_ASYMMETRY_MIN..=HAMMER_ASYMMETRY_MAX,
                "hammer asymmetry must be finite and between 0.1 and 0.9",
            );
        }
    }
}

pub(super) fn validate_physical_string(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    physical_string: &PhysicalStringDefinition,
) {
    let string_path = format!("{path}.generator.physical_string");
    validate_physical_exciter(
        diagnostics,
        &format!("{string_path}.exciter"),
        physical_string.exciter,
    );
    validate_range(
        diagnostics,
        format!("{string_path}.decay_seconds"),
        physical_string.decay_seconds,
        PHYSICAL_STRING_DECAY_SECONDS.min..=PHYSICAL_STRING_DECAY_SECONDS.max,
        "physical string decay_seconds must be finite and between 0.05 and 20 seconds",
    );
    validate_range(
        diagnostics,
        format!("{string_path}.brightness"),
        physical_string.brightness,
        PHYSICAL_STRING_BRIGHTNESS.min..=PHYSICAL_STRING_BRIGHTNESS.max,
        "physical string brightness must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{string_path}.stiffness"),
        physical_string.stiffness,
        PHYSICAL_STRING_STIFFNESS.min..=PHYSICAL_STRING_STIFFNESS.max,
        "physical string stiffness must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{string_path}.pick_position"),
        physical_string.pick_position,
        PHYSICAL_STRING_PICK_POSITION_MIN..=PHYSICAL_STRING_PICK_POSITION_MAX,
        "physical string pick_position must be finite and between 0.05 and 0.5",
    );
    validate_range(
        diagnostics,
        format!("{string_path}.coupling"),
        physical_string.coupling,
        PHYSICAL_STRING_COUPLING.min..=PHYSICAL_STRING_COUPLING.max,
        "physical string coupling must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{string_path}.body_resonance"),
        physical_string.body_resonance,
        PHYSICAL_STRING_BODY_RESONANCE.min..=PHYSICAL_STRING_BODY_RESONANCE.max,
        "physical string body_resonance must be finite and between 0 and 1",
    );
}

pub(super) fn validate_modal(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    modal: &ModalDefinition,
) {
    let modal_path = format!("{path}.generator.modal");
    validate_physical_exciter(diagnostics, &format!("{modal_path}.exciter"), modal.exciter);
    if !matches!(modal.mode_count, 4 | 8 | 12 | 16 | 20 | 24) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::ValueOutOfRange,
                "modal mode_count must be one of 4, 8, 12, 16, 20, or 24",
            )
            .with_path(format!("{modal_path}.mode_count")),
        );
    }
    validate_range(
        diagnostics,
        format!("{modal_path}.structure"),
        modal.structure,
        MODAL_STRUCTURE.min..=MODAL_STRUCTURE.max,
        "modal structure must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{modal_path}.brightness"),
        modal.brightness,
        MODAL_BRIGHTNESS.min..=MODAL_BRIGHTNESS.max,
        "modal brightness must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{modal_path}.decay"),
        modal.decay,
        MODAL_DECAY.min..=MODAL_DECAY.max,
        "modal decay must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{modal_path}.position"),
        modal.position,
        MODAL_POSITION.min..=MODAL_POSITION.max,
        "modal position must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{modal_path}.stereo_width"),
        modal.stereo_width,
        MODAL_STEREO_WIDTH.min..=MODAL_STEREO_WIDTH.max,
        "modal stereo_width must be finite and between 0 and 1",
    );
}

pub(super) fn validate_additive(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    additive: &AdditiveDefinition,
) {
    let additive_path = format!("{path}.generator.additive");
    if !(1..=MAX_PARTIALS).contains(&additive.partials.len()) {
        diagnostics.push(
            Diagnostic::error(
                if additive.partials.is_empty() {
                    DiagnosticCode::RequiredFieldMissing
                } else {
                    DiagnosticCode::GeneratorResourceLimitExceeded
                },
                format!("additive partials must contain between 1 and {MAX_PARTIALS} entries"),
            )
            .with_path(format!("{additive_path}.partials")),
        );
    }
    validate_range(
        diagnostics,
        format!("{additive_path}.morph"),
        additive.morph,
        ADDITIVE_MORPH.min..=ADDITIVE_MORPH.max,
        "additive morph must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{additive_path}.spectrum_tilt_db_per_octave"),
        additive.spectrum_tilt_db_per_octave,
        ADDITIVE_SPECTRUM_TILT.min..=ADDITIVE_SPECTRUM_TILT.max,
        "additive spectrum tilt must be finite and between -24 and 12 dB per octave",
    );
    validate_range(
        diagnostics,
        format!("{additive_path}.inharmonicity"),
        additive.inharmonicity,
        ADDITIVE_INHARMONICITY.min..=ADDITIVE_INHARMONICITY.max,
        "additive inharmonicity must be finite and between 0 and 1",
    );

    let mut ids = HashSet::new();
    let mut has_signal = false;
    for (index, partial) in additive.partials.iter().enumerate() {
        let partial_path = format!("{additive_path}.partials[{index}]");
        if partial.id.trim().is_empty() {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::RequiredFieldMissing,
                    "additive partial id must not be empty",
                )
                .with_path(format!("{partial_path}.id")),
            );
        }
        if !ids.insert(partial.id.clone()) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::IdDuplicated,
                    "additive partial id must be unique",
                )
                .with_path(format!("{partial_path}.id")),
            );
        }
        validate_range(
            diagnostics,
            format!("{partial_path}.ratio"),
            partial.ratio,
            0.125..=64.0,
            "additive partial ratio must be finite and between 0.125 and 64",
        );
        validate_range(
            diagnostics,
            format!("{partial_path}.amplitude_a"),
            partial.amplitude_a,
            0.0..=1.0,
            "additive partial amplitude_a must be finite and between 0 and 1",
        );
        validate_range(
            diagnostics,
            format!("{partial_path}.amplitude_b"),
            partial.amplitude_b,
            0.0..=1.0,
            "additive partial amplitude_b must be finite and between 0 and 1",
        );
        validate_range(
            diagnostics,
            format!("{partial_path}.phase"),
            partial.phase,
            0.0..=1.0,
            "additive partial phase must be finite and between 0 and 1",
        );
        has_signal |= partial.amplitude_a > 0.0 || partial.amplitude_b > 0.0;
        if let Some(envelope) = partial.envelope {
            validate_adsr(diagnostics, &partial_path, envelope);
        }
    }
    if !additive.partials.is_empty() && !has_signal {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::DefinitionError,
                "additive spectra must contain at least one non-zero amplitude",
            )
            .with_path(format!("{additive_path}.partials")),
        );
    }
}

pub(super) fn validate_formant(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    formant: &FormantDefinition,
) {
    let formant_path = format!("{path}.generator.formant");
    if !(1..=8).contains(&formant.profiles.len()) {
        diagnostics.push(
            Diagnostic::error(
                if formant.profiles.is_empty() {
                    DiagnosticCode::RequiredFieldMissing
                } else {
                    DiagnosticCode::GeneratorResourceLimitExceeded
                },
                "formant profiles must contain between 1 and 8 entries",
            )
            .with_path(format!("{formant_path}.profiles")),
        );
    }
    if !(1..=MAX_PARTIALS).contains(&usize::from(formant.partial_count)) {
        diagnostics.push(
            Diagnostic::error(
                if formant.partial_count == 0 {
                    DiagnosticCode::RequiredFieldMissing
                } else {
                    DiagnosticCode::GeneratorResourceLimitExceeded
                },
                format!("formant partial_count must be between 1 and {MAX_PARTIALS}"),
            )
            .with_path(format!("{formant_path}.partial_count")),
        );
    }
    validate_range(
        diagnostics,
        format!("{formant_path}.vowel_position"),
        formant.vowel_position,
        FORMANT_VOWEL_POSITION.min..=FORMANT_VOWEL_POSITION.max,
        "formant vowel_position must be finite and between 0 and 1",
    );
    super::validate_pitch_ratio(
        diagnostics,
        format!("{formant_path}.formant_shift_cents"),
        formant.formant_shift_cents,
    );
    validate_range(
        diagnostics,
        format!("{formant_path}.throat"),
        formant.throat,
        FORMANT_THROAT.min..=FORMANT_THROAT.max,
        "formant throat must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{formant_path}.spectral_tilt_db_per_octave"),
        formant.spectral_tilt_db_per_octave,
        FORMANT_SPECTRAL_TILT.min..=FORMANT_SPECTRAL_TILT.max,
        "formant spectral tilt must be finite and between -24 and 12 dB per octave",
    );

    validate_range(
        diagnostics,
        format!("{formant_path}.aspiration"),
        formant.aspiration,
        0.0..=1.0,
        "formant aspiration must be finite and between 0 and 1",
    );

    validate_formant_profiles(
        diagnostics,
        &format!("{formant_path}.profiles"),
        &formant.profiles,
    );
}

pub(super) fn validate_formant_profiles(
    diagnostics: &mut Vec<Diagnostic>,
    profiles_path: &str,
    profiles: &[FormantProfileDefinition],
) {
    let mut ids = HashSet::new();
    for (profile_index, profile) in profiles.iter().enumerate() {
        let profile_path = format!("{profiles_path}[{profile_index}]");
        if profile.id.trim().is_empty() {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::RequiredFieldMissing,
                    "formant profile id must not be empty",
                )
                .with_path(format!("{profile_path}.id")),
            );
        }
        if !ids.insert(profile.id.clone()) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::IdDuplicated,
                    "formant profile id must be unique",
                )
                .with_path(format!("{profile_path}.id")),
            );
        }
        validate_formant_bands(diagnostics, &profile_path, &profile.formants);
    }
}

fn validate_formant_bands(
    diagnostics: &mut Vec<Diagnostic>,
    profile_path: &str,
    bands: &[FormantBandDefinition],
) {
    if bands.len() != 5 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::DefinitionError,
                "formant profile must contain exactly 5 bands",
            )
            .with_path(format!("{profile_path}.formants")),
        );
    }
    let mut previous_frequency: Option<f32> = None;
    for (band_index, band) in bands.iter().enumerate() {
        let band_path = format!("{profile_path}.formants[{band_index}]");
        validate_range(
            diagnostics,
            format!("{band_path}.frequency_hz"),
            band.frequency_hz,
            100.0..=12_000.0,
            "formant frequency must be finite and between 100 and 12000 Hz",
        );
        validate_range(
            diagnostics,
            format!("{band_path}.bandwidth_hz"),
            band.bandwidth_hz,
            20.0..=5_000.0,
            "formant bandwidth must be finite and between 20 and 5000 Hz",
        );
        validate_range(
            diagnostics,
            format!("{band_path}.gain_db"),
            band.gain_db,
            -60.0..=12.0,
            "formant gain must be finite and between -60 and 12 dB",
        );
        if let Some(previous) = previous_frequency {
            if previous.is_finite()
                && band.frequency_hz.is_finite()
                && band.frequency_hz <= previous
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::DefinitionError,
                        "formant frequencies must be strictly ascending",
                    )
                    .with_path(format!("{band_path}.frequency_hz")),
                );
            }
        }
        previous_frequency = Some(band.frequency_hz);
    }
}

pub(super) fn validate_trigger(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    trigger: LayerTriggerDefinition,
) {
    if trigger.key_min > trigger.key_max || trigger.key_max > 127 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::LayerRangeInvalid,
                "key range must be between 0 and 127 with min <= max",
            )
            .with_path(format!("{path}.trigger")),
        );
    }
    if trigger.velocity_min == 0
        || trigger.velocity_min > trigger.velocity_max
        || trigger.velocity_max > 127
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::LayerRangeInvalid,
                "velocity range must be between 1 and 127 with min <= max",
            )
            .with_path(format!("{path}.trigger")),
        );
    }
}

pub(super) fn validate_adsr(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    envelope: AdsrDefinition,
) {
    for (field, value) in [
        ("attack_seconds", envelope.attack_seconds),
        ("decay_seconds", envelope.decay_seconds),
        ("release_seconds", envelope.release_seconds),
    ] {
        validate_range(
            diagnostics,
            format!("{path}.envelope.{field}"),
            value,
            0.0..=30.0,
            "envelope time must be finite and between 0 and 30 seconds",
        );
    }
    validate_range(
        diagnostics,
        format!("{path}.envelope.sustain_level"),
        envelope.sustain_level,
        0.0..=1.0,
        "sustain_level must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{path}.envelope.decay_depth_db"),
        envelope.decay_depth_db,
        40.0..=96.0,
        "decay_depth_db must be finite and between 40 and 96 dB",
    );
}

#[cfg(test)]
mod tests {
    use crate::definition::tests::definition;
    use crate::definition::{
        AdsrDefinition, AssetReference, GeneratorDefinition, InstrumentDefinition,
        LayerTriggerDefinition, LayerTriggerEvent, MonoChannelMode, NoiseColor, NoiseDefinition,
        OperatorAlgorithm, OperatorDefinition, OperatorModulationDefinition,
        OperatorModulationMode, OscillatorDefinition, OscillatorWaveform,
        OversamplingModeDefinition, SampleDefinition, SampleInterpolation, SampleLoopDefinition,
        SampleNormalizationDefinition, SampleNormalizationMeasure, SampleNormalizationScope,
        SampleNoteOffBehavior, SamplePlaybackDirection, SampleRegionDefinition,
        SampleStretchOptions, SampleStretchPreset, SampleTimeDefinition, SampleZoneDefinition,
        SampleZonePlaybackDefinition, UnisonDefinition, WavetableDefinition,
        WavetableFramePhaseMode,
    };
    use crate::diagnostics::DiagnosticCode;
    use crate::{
        CompileContext, ProcessEventKind, ProcessSpec, RenderRequest, ScheduledEvent,
        compile_instrument, render_instrument,
    };

    fn sample_zone(
        id: &str,
        key_min: u8,
        key_max: u8,
        velocity_min: u8,
        velocity_max: u8,
        round_robin_group: Option<&str>,
        playback: SampleZonePlaybackDefinition,
    ) -> SampleZoneDefinition {
        SampleZoneDefinition {
            id: id.to_owned(),
            asset: AssetReference {
                path: "test.wav".to_owned(),
                sha256: None,
            },
            root_note: 60,
            pitch_tracking: true,
            gain_db: 0.0,
            key_min,
            key_max,
            velocity_min,
            velocity_max,
            round_robin_group: round_robin_group.map(str::to_owned),
            playback,
        }
    }

    fn set_sample_zone_midi_field(zone: &mut SampleZoneDefinition, field: &str, value: u8) {
        match field {
            "root_note" => zone.root_note = value,
            "key_min" => zone.key_min = value,
            "key_max" => zone.key_max = value,
            "velocity_min" => zone.velocity_min = value,
            "velocity_max" => zone.velocity_max = value,
            _ => panic!("unknown sample zone MIDI field: {field}"),
        }
    }

    fn sample_definition(zones: Vec<SampleZoneDefinition>) -> InstrumentDefinition {
        let mut value = definition();
        value.layers[0].generator = GeneratorDefinition::Sample(SampleDefinition {
            interpolation: SampleInterpolation::Cubic,
            note_off_behavior: SampleNoteOffBehavior::Release,
            normalize: None,
            zones,
        });
        value
    }

    #[test]
    fn sample_defaults_round_trip_and_invalid_normalization_is_reported_at_its_field() {
        let mut value = sample_definition(vec![sample_zone(
            "main",
            0,
            127,
            1,
            127,
            None,
            SampleZonePlaybackDefinition {
                region: SampleRegionDefinition {
                    start_seconds: 0.0,
                    end_seconds: None,
                },
                direction: SamplePlaybackDirection::Forward,
                r#loop: None,
                time: SampleTimeDefinition::Resample,
            },
        )]);
        let json = serde_json::to_value(&value).expect("definition serializes");
        let sample = &json["layers"][0]["generator"]["sample"];
        assert!(sample.get("note_off_behavior").is_none());
        assert!(sample.get("normalize").is_none());
        let zone = &sample["zones"][0];
        assert!(zone.get("pitch_tracking").is_none());
        assert!(zone.get("gain_db").is_none());
        assert_eq!(
            serde_json::from_value::<InstrumentDefinition>(json).expect("defaults deserialize"),
            value
        );

        let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator else {
            unreachable!();
        };
        sample.normalize = Some(SampleNormalizationDefinition {
            scope: SampleNormalizationScope::Layer,
            measure: SampleNormalizationMeasure::Peak,
            target_db: f32::NAN,
            reference_zone: None,
        });
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ValueOutOfRange
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.normalize.target_db")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.normalize.reference_zone")
        }));

        let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator else {
            unreachable!();
        };
        let normalize = sample
            .normalize
            .as_mut()
            .expect("normalization is configured");
        normalize.scope = SampleNormalizationScope::Zone;
        normalize.target_db = -6.0;
        normalize.reference_zone = Some("main".to_owned());
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.normalize.reference_zone")
        }));
    }

    #[test]
    fn sample_one_shot_requires_note_on_and_unlooped_zones() {
        let mut value = sample_definition(vec![sample_zone(
            "hit",
            0,
            127,
            1,
            127,
            None,
            SampleZonePlaybackDefinition {
                region: SampleRegionDefinition {
                    start_seconds: 0.0,
                    end_seconds: None,
                },
                direction: SamplePlaybackDirection::Forward,
                r#loop: Some(SampleLoopDefinition {
                    start_seconds: 0.0,
                    end_seconds: 0.01,
                    crossfade_seconds: 0.0,
                }),
                time: SampleTimeDefinition::Resample,
            },
        )]);
        let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator else {
            unreachable!();
        };
        sample.note_off_behavior = SampleNoteOffBehavior::Ignore;
        value.layers[0].trigger.event = LayerTriggerEvent::NoteOff;

        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.note_off_behavior")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.loop")
        }));
    }

    fn operator_definition(
        mode: OperatorModulationMode,
        algorithm: OperatorAlgorithm,
    ) -> OperatorModulationDefinition {
        let envelope = AdsrDefinition {
            attack_seconds: 0.001,
            decay_seconds: 0.2,
            sustain_level: 0.4,
            release_seconds: 0.1,
            attack_curve: crate::definition::AdsrCurve::Logarithmic,
            decay_curve: crate::definition::AdsrCurve::Exponential,
            release_curve: crate::definition::AdsrCurve::Exponential,
            decay_depth_db: 60.0,
            declick: true,
        };
        OperatorModulationDefinition {
            mode,
            algorithm,
            operators: vec![
                OperatorDefinition {
                    ratio: 1.0,
                    detune_cents: 0.0,
                    level: 0.9,
                    modulation_amount: 0.0,
                    feedback: 0.0,
                    phase: 0.0,
                    envelope,
                },
                OperatorDefinition {
                    ratio: 2.0,
                    detune_cents: 0.0,
                    level: 0.0,
                    modulation_amount: 2.0,
                    feedback: 0.0,
                    phase: 0.0,
                    envelope,
                },
                OperatorDefinition {
                    ratio: 3.0,
                    detune_cents: 0.0,
                    level: 0.0,
                    modulation_amount: 1.0,
                    feedback: 0.0,
                    phase: 0.0,
                    envelope,
                },
                OperatorDefinition {
                    ratio: 5.0,
                    detune_cents: 0.0,
                    level: 0.0,
                    modulation_amount: 0.5,
                    feedback: 0.2,
                    phase: 0.0,
                    envelope,
                },
            ],
            phase_mode: crate::definition::PhaseMode::Reset,
            unison: None,
            oversampling: OversamplingModeDefinition::X2,
        }
    }

    #[test]
    fn sample_playback_and_trigger_event_serde_preserve_the_new_shape() {
        let playback: SampleZonePlaybackDefinition = serde_json::from_value(serde_json::json!({
            "region": {"start_seconds": 0.25, "end_seconds": null},
            "direction": "reverse",
            "loop": {
                "start_seconds": 0.5,
                "end_seconds": 1.5,
                "crossfade_seconds": 0.1
            },
            "time": {"mode": "resample"}
        }))
        .expect("sample playback parses");
        assert!((playback.region.start_seconds - 0.25).abs() < f32::EPSILON);
        assert_eq!(playback.region.end_seconds, None);
        assert_eq!(playback.direction, SamplePlaybackDirection::Reverse);
        assert_eq!(
            playback.r#loop,
            Some(SampleLoopDefinition {
                start_seconds: 0.5,
                end_seconds: 1.5,
                crossfade_seconds: 0.1,
            })
        );
        assert_eq!(playback.time, SampleTimeDefinition::Resample);

        let trigger: LayerTriggerDefinition = serde_json::from_value(serde_json::json!({
            "event": "note_off",
            "key_min": 0,
            "key_max": 127,
            "velocity_min": 1,
            "velocity_max": 127
        }))
        .expect("trigger event parses");
        assert_eq!(trigger.event, LayerTriggerEvent::NoteOff);

        let stretched: SampleTimeDefinition = serde_json::from_value(serde_json::json!({
            "mode": "fixed_stretch",
            "ratio": 1.5,
            "stretch": { "preset": "percussive", "formant_semitones": -2.0 }
        }))
        .expect("stretch options parse");
        let options = stretched.stretch_options().expect("stretch mode options");
        assert_eq!(options.preset, SampleStretchPreset::Percussive);
        assert!((options.formant_semitones + 2.0).abs() < f32::EPSILON);

        assert!(
            serde_json::from_value::<SampleTimeDefinition>(serde_json::json!({
                "mode": "fixed_stretch",
                "ratio": 1.0,
                "formant_semitones": -2.0
            }))
            .is_err(),
            "unknown time fields must be rejected"
        );
        assert!(
            serde_json::from_value::<SampleTimeDefinition>(serde_json::json!({
                "mode": "fixed_stretch",
                "ratio": 1.0,
                "stretch": { "formant_semitone": -2.0 }
            }))
            .is_err(),
            "unknown stretch fields must be rejected"
        );
    }

    #[test]
    fn oscillator_waveforms_use_tagged_objects() {
        let mut value = serde_json::to_value(definition()).expect("definition serializes");
        for waveform in ["sine", "saw", "square", "triangle"] {
            value["layers"][0]["generator"]["oscillator"]["waveform"] =
                serde_json::json!({"type": waveform});
            let parsed: InstrumentDefinition =
                serde_json::from_value(value.clone()).expect("basic waveform parses");
            assert!(matches!(
                parsed.layers[0].generator,
                GeneratorDefinition::Oscillator(OscillatorDefinition { .. })
            ));
        }
        value["layers"][0]["generator"]["oscillator"]["waveform"] =
            serde_json::json!({"type": "pulse", "pulse_width": 0.35});
        let parsed: InstrumentDefinition =
            serde_json::from_value(value).expect("pulse waveform parses");
        assert!(matches!(
            parsed.layers[0].generator,
            GeneratorDefinition::Oscillator(OscillatorDefinition {
                waveform: OscillatorWaveform::Pulse { pulse_width },
                ..
            }) if (pulse_width - 0.35).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn oscillator_and_noise_ranges_are_validated() {
        let mut value = definition();
        value.layers[0].generator = GeneratorDefinition::Oscillator(OscillatorDefinition {
            waveform: OscillatorWaveform::Pulse { pulse_width: 0.05 },
            phase_mode: crate::definition::PhaseMode::Reset,
            phase: 1.0,
            hard_sync: None,
            waveshaping: None,
            phase_distortion: None,
            wavefold: None,
            feedback: None,
            unison: None,
            nonlinear_scope: crate::definition::NonlinearScopeDefinition::default(),
        });
        assert_eq!(value.validate(), Vec::new());

        if let GeneratorDefinition::Oscillator(oscillator) = &mut value.layers[0].generator {
            oscillator.phase = -f32::EPSILON;
            if let OscillatorWaveform::Pulse { pulse_width } = &mut oscillator.waveform {
                *pulse_width = 0.95 + f32::EPSILON;
            }
        }
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.path.as_deref() == Some("layers[0].generator.oscillator.phase")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.path.as_deref()
                == Some("layers[0].generator.oscillator.waveform.pulse_width")
        }));

        value.layers[0].generator = GeneratorDefinition::Noise(NoiseDefinition {
            color: NoiseColor::Pink,
            seed: 42,
            stereo_correlation: 0.0,
        });
        assert_eq!(value.validate(), Vec::new());
        if let GeneratorDefinition::Noise(noise) = &mut value.layers[0].generator {
            noise.stereo_correlation = 1.0;
        }
        assert_eq!(value.validate(), Vec::new());
        if let GeneratorDefinition::Noise(noise) = &mut value.layers[0].generator {
            noise.stereo_correlation = 1.0 + f32::EPSILON;
        }
        assert!(value.validate().iter().any(|diagnostic| {
            diagnostic.path.as_deref() == Some("layers[0].generator.noise.stereo_correlation")
        }));
    }

    #[test]
    fn wavetable_definition_ranges_are_validated() {
        let mut value = definition();
        value.layers[0].generator = GeneratorDefinition::Wavetable(WavetableDefinition {
            asset: AssetReference {
                path: "table.wav".to_owned(),
                sha256: None,
            },
            frame_length: 64,
            channel_mode: MonoChannelMode::Mid,
            position: 0.0,
            phase_mode: crate::definition::PhaseMode::Reset,
            phase: 0.0,
            frame_phase_mode: WavetableFramePhaseMode::Preserve,
            unison: None,
        });
        if let GeneratorDefinition::Wavetable(wavetable) = &mut value.layers[0].generator {
            wavetable.frame_length = 2_048;
        }
        assert!(value.validate().is_empty(), "frame_length 2048 is valid");

        if let GeneratorDefinition::Wavetable(wavetable) = &mut value.layers[0].generator {
            wavetable.frame_length = 65;
            wavetable.position = -f32::EPSILON;
            wavetable.phase = 1.0 + f32::EPSILON;
            wavetable.unison = Some(UnisonDefinition {
                voices: 9,
                detune_cents: 0.0,
                detune_curve: crate::definition::UnisonDetuneCurve::SuperSaw,
                stereo_spread: 0.0,
                phase_spread: 0.0,
            });
        }
        let diagnostics = value.validate();
        for path in [
            "layers[0].generator.wavetable.frame_length",
            "layers[0].generator.wavetable.position",
            "layers[0].generator.wavetable.phase",
            "layers[0].generator.wavetable.unison.voices",
        ] {
            assert!(
                diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.path.as_deref() == Some(path)),
                "missing diagnostic for {path}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn generator_unknown_fields_are_rejected() {
        let mut value = serde_json::to_value(definition()).expect("definition serializes");
        value["layers"][0]["generator"]["oscillator"]["waveform"] =
            serde_json::json!({"type": "square", "unexpected": true});
        assert!(serde_json::from_value::<InstrumentDefinition>(value).is_err());

        let mut value = serde_json::to_value(definition()).expect("definition serializes");
        value["layers"][0]["generator"]["oscillator"]["waveform"] =
            serde_json::json!({"type": "square", "pulse_width": null});
        assert!(serde_json::from_value::<InstrumentDefinition>(value).is_err());

        let mut value = serde_json::to_value(definition()).expect("definition serializes");
        value["layers"][0]["generator"] = serde_json::json!({
            "noise": {
                "color": "white",
                "seed": 7,
                "stereo_correlation": 0.5,
                "unexpected": true
            }
        });
        assert!(serde_json::from_value::<InstrumentDefinition>(value).is_err());
    }

    #[test]
    fn sample_zone_ranges_and_mapping_are_validated() {
        let one_shot = SampleZonePlaybackDefinition {
            region: SampleRegionDefinition {
                start_seconds: 0.0,
                end_seconds: None,
            },
            direction: SamplePlaybackDirection::Forward,
            r#loop: None,
            time: SampleTimeDefinition::Resample,
        };
        let value = sample_definition(vec![
            sample_zone("soft", 0, 127, 1, 64, None, one_shot),
            sample_zone("hard", 0, 127, 65, 127, None, one_shot),
        ]);
        assert_eq!(value.validate(), Vec::new());

        let value = sample_definition(vec![
            sample_zone("hit_a", 60, 60, 1, 127, Some("hits"), one_shot),
            sample_zone("hit_b", 60, 60, 1, 127, Some("hits"), one_shot),
        ]);
        assert_eq!(value.validate(), Vec::new());

        let midi_fields = [
            ("root_note", "layers[0].generator.sample.zones[0].root_note"),
            ("key_min", "layers[0].generator.sample.zones[0].key_min"),
            ("key_max", "layers[0].generator.sample.zones[0].key_max"),
            (
                "velocity_min",
                "layers[0].generator.sample.zones[0].velocity_min",
            ),
            (
                "velocity_max",
                "layers[0].generator.sample.zones[0].velocity_max",
            ),
        ];
        for (field, path) in midi_fields {
            let mut value =
                sample_definition(vec![sample_zone("valid", 0, 127, 1, 127, None, one_shot)]);
            if let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator {
                set_sample_zone_midi_field(&mut sample.zones[0], field, 127);
            }
            assert!(value.validate().is_empty(), "{field}=127 must be valid");

            let mut value =
                sample_definition(vec![sample_zone("invalid", 0, 127, 1, 127, None, one_shot)]);
            if let GeneratorDefinition::Sample(sample) = &mut value.layers[0].generator {
                let zone = &mut sample.zones[0];
                match field {
                    "key_min" => zone.key_max = 255,
                    "velocity_min" => zone.velocity_max = 255,
                    _ => {}
                }
                set_sample_zone_midi_field(zone, field, 128);
            }
            let diagnostics = value.validate();
            assert!(
                diagnostics.iter().any(|diagnostic| {
                    diagnostic.code == DiagnosticCode::LayerRangeInvalid
                        && diagnostic.path.as_deref() == Some(path)
                }),
                "{field}=128 must report {path}: {diagnostics:?}"
            );
        }

        let mut value =
            sample_definition(vec![sample_zone("invalid", 60, 59, 1, 127, None, one_shot)]);
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::LayerRangeInvalid
                && diagnostic.path.as_deref() == Some("layers[0].generator.sample.zones[0].key_min")
        }));

        value.layers[0].generator = GeneratorDefinition::Sample(SampleDefinition {
            interpolation: SampleInterpolation::Cubic,
            note_off_behavior: SampleNoteOffBehavior::Release,
            normalize: None,
            zones: vec![
                sample_zone("a", 60, 60, 1, 127, None, one_shot),
                sample_zone("b", 60, 60, 1, 127, None, one_shot),
            ],
        });
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref() == Some("layers[0].generator.sample.zones[1].id")
        }));
    }

    #[test]
    fn sample_time_modes_validate_ratio_tempo_and_direction_constraints() {
        let fixed_playback = SampleZonePlaybackDefinition {
            region: SampleRegionDefinition {
                start_seconds: 0.0,
                end_seconds: None,
            },
            direction: SamplePlaybackDirection::Forward,
            r#loop: None,
            time: SampleTimeDefinition::FixedStretch {
                ratio: 2.5,
                stretch: SampleStretchOptions::default(),
            },
        };
        let diagnostics = sample_definition(vec![sample_zone(
            "fixed",
            0,
            127,
            1,
            127,
            None,
            fixed_playback,
        )])
        .validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::InvalidStretchRatio
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.time.ratio")
        }));

        let tempo_playback = SampleZonePlaybackDefinition {
            time: SampleTimeDefinition::TempoSync {
                source_bpm: 0.0,
                stretch: SampleStretchOptions::default(),
            },
            ..fixed_playback
        };
        let diagnostics = sample_definition(vec![sample_zone(
            "tempo",
            0,
            127,
            1,
            127,
            None,
            tempo_playback,
        )])
        .validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::InvalidSourceTempo
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.time.source_bpm")
        }));

        let reverse_playback = SampleZonePlaybackDefinition {
            direction: SamplePlaybackDirection::Reverse,
            time: SampleTimeDefinition::FixedStretch {
                ratio: 1.0,
                stretch: SampleStretchOptions::default(),
            },
            ..fixed_playback
        };
        let diagnostics = sample_definition(vec![sample_zone(
            "reverse",
            0,
            127,
            1,
            127,
            None,
            reverse_playback,
        )])
        .validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::UnsupportedPlaybackCombination
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback")
        }));
    }

    #[test]
    fn sample_forward_loop_requires_an_ordered_region_inside_the_zone() {
        let value = sample_definition(vec![sample_zone(
            "loop",
            0,
            127,
            1,
            127,
            None,
            SampleZonePlaybackDefinition {
                region: SampleRegionDefinition {
                    start_seconds: 1.0,
                    end_seconds: Some(2.0),
                },
                direction: SamplePlaybackDirection::Forward,
                r#loop: Some(SampleLoopDefinition {
                    start_seconds: 0.5,
                    end_seconds: 2.5,
                    crossfade_seconds: 0.0,
                }),
                time: SampleTimeDefinition::Resample,
            },
        )]);
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.loop.start_seconds")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.loop.end_seconds")
        }));
    }

    #[test]
    fn sample_loop_rejects_a_crossfade_longer_than_half_the_loop() {
        let value = sample_definition(vec![sample_zone(
            "crossfade",
            0,
            127,
            1,
            127,
            None,
            SampleZonePlaybackDefinition {
                region: SampleRegionDefinition {
                    start_seconds: 0.0,
                    end_seconds: Some(2.0),
                },
                direction: SamplePlaybackDirection::Forward,
                r#loop: Some(SampleLoopDefinition {
                    start_seconds: 0.5,
                    end_seconds: 1.5,
                    crossfade_seconds: 0.51,
                }),
                time: SampleTimeDefinition::Resample,
            },
        )]);
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::DefinitionError
                && diagnostic.path.as_deref()
                    == Some("layers[0].generator.sample.zones[0].playback.loop.crossfade_seconds")
        }));
    }

    #[test]
    fn operator_algorithms_compile_and_render() {
        for algorithm in [
            OperatorAlgorithm::Stack4,
            OperatorAlgorithm::Stack3PlusCarrier,
            OperatorAlgorithm::TwoStacks,
            OperatorAlgorithm::ForkToCarrier,
            OperatorAlgorithm::TwoModulatorsPlusCarrier,
            OperatorAlgorithm::ThreeModulators,
            OperatorAlgorithm::SharedModulator,
            OperatorAlgorithm::Parallel,
        ] {
            let mut value = definition();
            let mut operator = operator_definition(OperatorModulationMode::Phase, algorithm);
            let topology = algorithm.topology();
            for (index, operator) in operator.operators.iter_mut().enumerate() {
                if topology.carrier_mask & (1_u8 << index) == 0 {
                    operator.level = 0.0;
                }
                let has_output = topology
                    .incoming_masks
                    .iter()
                    .any(|mask| mask & (1_u8 << index) != 0);
                if !has_output {
                    operator.modulation_amount = 0.0;
                }
            }
            value.layers[0].generator = GeneratorDefinition::OperatorModulation(operator);
            assert!(value.validate().is_empty(), "{algorithm:?} must validate");

            let result = compile_instrument(
                &value,
                &CompileContext {
                    definition_base_dir: ".".into(),
                    process_spec: ProcessSpec::new(48_000.0, 257, 0, 2)
                        .expect("valid process spec"),
                },
            );
            let instrument = result
                .instrument
                .unwrap_or_else(|| panic!("{algorithm:?} must compile: {:?}", result.diagnostics));
            let audio = render_instrument(
                instrument,
                RenderRequest {
                    sample_rate: 48_000.0,
                    block_size: 257,
                    duration_frames: 1_024,
                    tail_frames: 0,
                },
                &[ScheduledEvent {
                    absolute_frame: 0,
                    kind: ProcessEventKind::NoteOn {
                        note_id: 1,
                        note_number: 60,
                        velocity: 100,
                    },
                }],
            )
            .unwrap_or_else(|error| panic!("{algorithm:?} must render: {error}"));

            assert_eq!(audio.channels.len(), 2);
            assert!(
                audio
                    .channels
                    .iter()
                    .flatten()
                    .all(|sample| sample.is_finite()),
                "{algorithm:?} rendered non-finite audio"
            );
            assert!(
                audio
                    .channels
                    .iter()
                    .flatten()
                    .any(|sample| sample.abs() > 1.0e-5),
                "{algorithm:?} rendered silence"
            );
        }
    }

    #[test]
    fn operator_algorithms_use_stable_definition_names() {
        let names = [
            (OperatorAlgorithm::Stack4, "\"stack_4\""),
            (
                OperatorAlgorithm::Stack3PlusCarrier,
                "\"stack_3_plus_carrier\"",
            ),
            (OperatorAlgorithm::TwoStacks, "\"two_stacks\""),
            (OperatorAlgorithm::ForkToCarrier, "\"fork_to_carrier\""),
            (
                OperatorAlgorithm::TwoModulatorsPlusCarrier,
                "\"two_modulators_plus_carrier\"",
            ),
            (OperatorAlgorithm::ThreeModulators, "\"three_modulators\""),
            (OperatorAlgorithm::SharedModulator, "\"shared_modulator\""),
            (OperatorAlgorithm::Parallel, "\"parallel\""),
        ];
        for (algorithm, expected) in names {
            assert_eq!(
                serde_json::to_string(&algorithm).expect("algorithm serializes"),
                expected
            );
        }
    }

    #[test]
    fn operator_definition_validates_four_operator_contract() {
        let mut value = definition();
        value.layers[0].generator = GeneratorDefinition::OperatorModulation(operator_definition(
            OperatorModulationMode::Phase,
            OperatorAlgorithm::Stack4,
        ));
        assert_eq!(value.validate(), Vec::new());

        {
            let GeneratorDefinition::OperatorModulation(operator_modulation) =
                &mut value.layers[0].generator
            else {
                panic!("operator fixture must use the operator generator");
            };
            operator_modulation.operators[0].ratio = 0.1;
            operator_modulation.operators[1].feedback = 0.1;
            operator_modulation.operators[1].level = 0.1;
            operator_modulation.operators[0].modulation_amount = 0.6;
        }
        let diagnostics = value.validate();
        for path in [
            "layers[0].generator.operator_modulation.operators[0].ratio",
            "layers[0].generator.operator_modulation.operators[1].level",
            "layers[0].generator.operator_modulation.operators[0].modulation_amount",
        ] {
            assert!(
                diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.path.as_deref() == Some(path)),
                "missing diagnostic for {path}: {diagnostics:?}"
            );
        }

        if let GeneratorDefinition::OperatorModulation(operator_modulation) =
            &mut value.layers[0].generator
        {
            operator_modulation.operators.truncate(3);
        }
        let diagnostics = value.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.path.as_deref() == Some("layers[0].generator.operator_modulation.operators")
        }));
    }

    #[test]
    fn amplitude_and_ring_reject_feedback() {
        for mode in [
            OperatorModulationMode::Amplitude,
            OperatorModulationMode::Ring,
        ] {
            let mut value = definition();
            let mut operator = operator_definition(mode, OperatorAlgorithm::Stack4);
            operator.operators[3].feedback = 0.1;
            value.layers[0].generator = GeneratorDefinition::OperatorModulation(operator);
            let diagnostics = value.validate();
            assert!(diagnostics.iter().any(|diagnostic| {
                diagnostic.path.as_deref()
                    == Some("layers[0].generator.operator_modulation.operators[3].feedback")
            }));
        }
    }
}
