use super::generator::validate_formant_profiles;
use super::{AssetReference, FormantProfileDefinition, validate_range};

use serde::{Deserialize, Serialize};

use std::collections::HashSet;

use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::parameter::generator::{FORMANT_THROAT, FORMANT_VOWEL_POSITION};
use crate::parameter::is_component_id;

const MAX_CONVOLUTION_PROCESSORS: usize = 2;
const MAX_DELAY_PROCESSORS: usize = 4;
/// Maximum number of feed-forward delay taps.
pub const MAX_DELAY_TAPS: usize = 8;
/// Lowest cutoff accepted by the filter and ladder filter processors.
/// Lowest cutoff accepted by the filter and ladder filter processors.
pub const FILTER_CUTOFF_HZ_MIN: f32 = 20.0;
/// Highest cutoff accepted by the filter and ladder filter processors.
pub(crate) const FILTER_CUTOFF_HZ_MAX: f32 = 20_000.0;

/// Processor definitions supported by the fixed signal pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProcessorDefinition {
    /// State-variable filter.
    Filter(FilterProcessorDefinition),
    /// Four-pole nonlinear low-pass ladder filter.
    LadderFilter(LadderFilterProcessorDefinition),
    /// Soft-clipping drive.
    Drive(DriveProcessorDefinition),
    /// Fixed three-band equalizer.
    Eq(EqProcessorDefinition),
    /// Five-band formant filter bank.
    Formant(FormantProcessorDefinition),
    /// Tuned feedback resonator.
    Resonator(ResonatorProcessorDefinition),
    /// Sample-rate reducer and quantizer.
    Bitcrusher(BitcrusherProcessorDefinition),
    /// Stereo chorus.
    Chorus(ChorusProcessorDefinition),
    /// Stereo flanger.
    Flanger(FlangerProcessorDefinition),
    /// Stereo phaser.
    Phaser(PhaserProcessorDefinition),
    /// Global frequency translation effect.
    FrequencyShifter(FrequencyShifterProcessorDefinition),
    /// Stereo feedback delay.
    Delay(DelayProcessorDefinition),
    /// Stereo plate reverb.
    Reverb(ReverbProcessorDefinition),
    /// Global impulse-response convolution effect.
    Convolution(ConvolutionProcessorDefinition),
    /// Stereo-linked self-keyed gate.
    Gate(GateProcessorDefinition),
    /// Global filter-bank vocoder driven by external audio.
    Vocoder(VocoderProcessorDefinition),
    /// Global amplitude-envelope transfer driven by external audio.
    EnvelopeTransfer(EnvelopeTransferProcessorDefinition),
    /// Global streaming spectral magnitude morph driven by external audio.
    SpectralMorph(SpectralMorphProcessorDefinition),
    /// Stereo-linked transient and sustain shaper.
    TransientShaper(TransientShaperProcessorDefinition),
    /// Stereo-linked compressor.
    Compressor(CompressorProcessorDefinition),
    /// Zero-latency stereo-linked limiter.
    Limiter(LimiterProcessorDefinition),
}

impl ProcessorDefinition {
    /// Return the stable processor identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Filter(value) => &value.id,
            Self::LadderFilter(value) => &value.id,
            Self::Drive(value) => &value.id,
            Self::Eq(value) => &value.id,
            Self::Formant(value) => &value.id,
            Self::Resonator(value) => &value.id,
            Self::Bitcrusher(value) => &value.id,
            Self::Chorus(value) => &value.id,
            Self::Flanger(value) => &value.id,
            Self::Phaser(value) => &value.id,
            Self::FrequencyShifter(value) => &value.id,
            Self::Delay(value) => &value.id,
            Self::Reverb(value) => &value.id,
            Self::Convolution(value) => &value.id,
            Self::Gate(value) => &value.id,
            Self::Vocoder(value) => &value.id,
            Self::EnvelopeTransfer(value) => &value.id,
            Self::SpectralMorph(value) => &value.id,
            Self::TransientShaper(value) => &value.id,
            Self::Compressor(value) => &value.id,
            Self::Limiter(value) => &value.id,
        }
    }
}

/// Oversampling applied by a nonlinear processor or generator stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OversamplingModeDefinition {
    /// Use the engine sample rate.
    #[default]
    #[serde(rename = "none")]
    None,
    /// Use twice the engine sample rate.
    #[serde(rename = "2x")]
    X2,
    /// Use four times the engine sample rate.
    #[serde(rename = "4x")]
    X4,
}

pub(crate) fn default_oversampling_2x() -> OversamplingModeDefinition {
    OversamplingModeDefinition::X2
}

fn default_delay_low_pass_hz() -> f32 {
    12_000.0
}

fn default_delay_high_pass_hz() -> f32 {
    80.0
}

fn default_vocoder_unvoiced_mix() -> f32 {
    0.25
}

fn default_reverb_low_cut_hz() -> f32 {
    100.0
}

fn default_reverb_early_reflections_mix() -> f32 {
    0.25
}

fn default_ladder_passband_compensation() -> f32 {
    0.5
}

fn default_eq_q() -> f32 {
    std::f32::consts::FRAC_1_SQRT_2
}

fn default_drive_pre_high_pass_hz() -> f32 {
    20.0
}

fn default_drive_post_low_pass_hz() -> f32 {
    18_000.0
}

fn default_true() -> bool {
    true
}

/// Slope of an equalizer high-pass or low-pass section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EqSlopeDefinition {
    /// Single second-order Butterworth section.
    #[default]
    Db12,
    /// Two cascaded second-order Butterworth sections.
    Db24,
}

/// Ordering of the five formant band-pass filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FormantTopologyDefinition {
    /// Summed band-pass filters with alternating polarity.
    #[default]
    Parallel,
    /// Cascaded peaking filters.
    Cascade,
}

/// Nonlinear transfer curve used by the drive processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriveTopologyDefinition {
    /// Symmetric `tanh` saturation.
    #[default]
    SoftClip,
    /// Asymmetric tube saturation with even harmonics.
    Tube,
    /// Hard clipping.
    HardClip,
    /// Sine wavefolding.
    Fold,
}

/// Output mode selected from the state-variable filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilterModeDefinition {
    /// Low-pass output.
    #[default]
    LowPass,
    /// High-pass output.
    HighPass,
    /// Band-pass output.
    BandPass,
    /// Notch output.
    Notch,
}

/// State-variable filter processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Filter output mode.
    #[serde(default)]
    pub mode: FilterModeDefinition,
    /// Cutoff frequency in Hz.
    pub cutoff_hz: f32,
    /// Normalized resonance.
    pub resonance: f32,
}

/// Four-pole nonlinear low-pass ladder filter settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LadderFilterProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Cutoff frequency in Hz.
    pub cutoff_hz: f32,
    /// Normalized resonance.
    pub resonance: f32,
    /// Normalized input drive.
    pub drive: f32,
    /// Passband gain compensation applied with the resonance feedback.
    #[serde(default = "default_ladder_passband_compensation")]
    pub passband_compensation: f32,
    /// Oversampling applied by the nonlinear filter core.
    #[serde(default = "default_oversampling_2x")]
    pub oversampling: OversamplingModeDefinition,
}

/// Soft-clipping drive processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriveProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Saturation amount.
    pub amount: f32,
    /// Dry/wet mix.
    pub mix: f32,
    /// Nonlinear transfer curve.
    #[serde(default)]
    pub topology: DriveTopologyDefinition,
    /// Oversampling applied by the nonlinear stage.
    #[serde(default = "default_oversampling_2x")]
    pub oversampling: OversamplingModeDefinition,
    /// High-pass cutoff applied before the nonlinear stage in Hz.
    #[serde(default = "default_drive_pre_high_pass_hz")]
    pub pre_high_pass_hz: f32,
    /// Low-pass cutoff applied after the nonlinear stage in Hz.
    #[serde(default = "default_drive_post_low_pass_hz")]
    pub post_low_pass_hz: f32,
}

/// Fixed three-band equalizer processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EqProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Low-shelf midpoint in Hz.
    pub low_frequency_hz: f32,
    /// Low-shelf gain in dB.
    pub low_gain_db: f32,
    /// Mid peaking center frequency in Hz.
    pub mid_frequency_hz: f32,
    /// Mid peaking gain in dB.
    pub mid_gain_db: f32,
    /// Mid peaking Q factor.
    pub mid_q: f32,
    /// High-shelf midpoint in Hz.
    pub high_frequency_hz: f32,
    /// High-shelf gain in dB.
    pub high_gain_db: f32,
    /// Low-shelf Q factor.
    #[serde(default = "default_eq_q")]
    pub low_q: f32,
    /// High-shelf Q factor.
    #[serde(default = "default_eq_q")]
    pub high_q: f32,
    /// High-pass cutoff applied before the shelves in Hz.
    #[serde(default)]
    pub high_pass_hz: Option<f32>,
    /// High-pass slope.
    #[serde(default)]
    pub high_pass_slope: EqSlopeDefinition,
    /// Low-pass cutoff applied after the shelves in Hz.
    #[serde(default)]
    pub low_pass_hz: Option<f32>,
    /// Low-pass slope.
    #[serde(default)]
    pub low_pass_slope: EqSlopeDefinition,
}

/// Five-band formant filter bank settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormantProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Position between the first and last formant profiles.
    pub vowel_position: f32,
    /// Frequency shift applied to formant centers and bandwidths in cents.
    pub formant_shift_cents: f32,
    /// Formant bandwidth control.
    pub throat: f32,
    /// Ordered formant profiles.
    pub profiles: Vec<FormantProfileDefinition>,
    /// Dry/wet mix.
    pub mix: f32,
    /// Band-pass ordering used by the filter bank.
    #[serde(default)]
    pub topology: FormantTopologyDefinition,
}

/// Tuned feedback resonator processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResonatorProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Resonance frequency in Hz.
    pub frequency_hz: f32,
    /// Approximate T60 decay in seconds.
    pub decay_seconds: f32,
    /// High-frequency damping amount.
    pub damping: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Bitcrusher processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BitcrusherProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Fractional quantizer bit depth.
    pub bit_depth: f32,
    /// Fraction of the input sample rate retained by sample-and-hold.
    pub sample_rate_ratio: f32,
    /// Dry/wet mix.
    pub mix: f32,
    /// TPDF dither applied before quantization.
    #[serde(default = "default_true")]
    pub dither: bool,
    /// Optional low-pass cutoff applied to the reduced-rate output in Hz.
    #[serde(default)]
    pub post_filter_hz: Option<f32>,
}

/// Chorus processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChorusProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Center delay in milliseconds.
    pub delay_ms: f32,
    /// LFO rate in Hz.
    pub rate_hz: f32,
    /// Delay modulation depth.
    pub depth: f32,
    /// Positive feedback amount.
    pub feedback: f32,
    /// Stereo LFO phase width.
    pub width: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Flanger processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlangerProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Center delay in milliseconds.
    pub delay_ms: f32,
    /// LFO rate in Hz.
    pub rate_hz: f32,
    /// Delay modulation depth.
    pub depth: f32,
    /// Positive or negative feedback amount.
    pub feedback: f32,
    /// Stereo LFO phase width.
    pub width: f32,
    /// Whether the wet path crosses zero relative delay.
    #[serde(default)]
    pub through_zero: bool,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Phaser processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaserProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Number of first-order all-pass stages.
    pub stages: u8,
    /// Sweep center frequency in Hz.
    pub center_hz: f32,
    /// Sweep width in octaves.
    pub sweep_octaves: f32,
    /// LFO rate in Hz.
    pub rate_hz: f32,
    /// Sweep depth.
    pub depth: f32,
    /// Positive or negative feedback amount.
    pub feedback: f32,
    /// Stereo LFO phase width.
    pub width: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Frequency shifter settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrequencyShifterProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Constant frequency offset in Hz.
    pub shift_hz: f32,
    /// Stereo shift direction.
    #[serde(default)]
    pub stereo_mode: FrequencyShifterStereoMode,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Stereo shift direction mode for the frequency shifter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrequencyShifterStereoMode {
    /// Shift left and right channels in the same direction.
    #[default]
    Linked,
    /// Shift left by `+shift_hz` and right by `-shift_hz`.
    Opposite,
}

/// Convolution processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvolutionProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Impulse-response asset.
    pub ir: AssetReference,
    /// Wet gain in decibels.
    pub gain_db: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Stereo delay processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Primary delay time.
    pub time: DelayTimeDefinition,
    /// Feedback routing mode.
    pub feedback_mode: DelayFeedbackMode,
    /// Feedback amount.
    pub feedback: f32,
    /// Additional feed-forward taps.
    pub taps: Vec<DelayTapDefinition>,
    /// Feedback low-pass cutoff in Hz.
    #[serde(default = "default_delay_low_pass_hz")]
    pub low_pass_hz: f32,
    /// Feedback high-pass cutoff in Hz.
    #[serde(default = "default_delay_high_pass_hz")]
    pub high_pass_hz: f32,
    /// Feedback saturation amount.
    #[serde(default)]
    pub drive: f32,
    /// Wow and flutter modulation amount.
    #[serde(default)]
    pub modulation: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Unit used by a delay time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayTimeUnit {
    /// Wall-clock seconds.
    Seconds,
    /// Quarter-note beats.
    Beats,
}

/// Delay time written in seconds or quarter-note beats.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayTimeDefinition {
    /// Time value in the selected unit.
    pub value: f32,
    /// Time unit.
    pub unit: DelayTimeUnit,
}

/// Feedback routing mode for a stereo delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayFeedbackMode {
    /// Feed each channel back into itself.
    Stereo,
    /// Cross-feed the delayed channels.
    PingPong,
}

/// One feed-forward delay tap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayTapDefinition {
    /// Tap time.
    pub time: DelayTimeDefinition,
    /// Tap gain in decibels.
    pub gain_db: f32,
}

/// Self-keyed stereo gate settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Opening threshold in decibels.
    pub threshold_db: f32,
    /// Opening/closing hysteresis in decibels.
    pub hysteresis_db: f32,
    /// Opening attack in milliseconds.
    pub attack_ms: f32,
    /// Hold time in milliseconds.
    pub hold_ms: f32,
    /// Closing release in milliseconds.
    pub release_ms: f32,
    /// Closed-state attenuation in decibels.
    pub range_db: f32,
    /// Signal used by the detector.
    pub detector: DynamicsDetectorDefinition,
    /// Detector lookahead in milliseconds.
    #[serde(default = "default_gate_lookahead_ms")]
    pub lookahead_ms: f32,
}

/// Signal source used by a dynamics detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DynamicsDetectorDefinition {
    /// Detect the signal currently passing through the processor.
    SelfSignal,
    /// Detect the aligned external audio bus.
    ExternalAudio,
}

/// Detection law used by a compressor sidechain detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompressorDetectionMode {
    /// Instantaneous stereo peak detection.
    #[default]
    Peak,
    /// Exponentially smoothed RMS detection.
    Rms,
    /// Equal blend of instantaneous peak and RMS detection.
    PeakRms,
}

/// Detection law used by an envelope-transfer detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeDetectionMode {
    /// Instantaneous stereo peak detection.
    #[default]
    Peak,
    /// Exponentially smoothed RMS detection.
    Rms,
}

/// Transient and sustain shaping settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientShaperProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Attack emphasis or reduction.
    pub attack: f32,
    /// Sustain emphasis or reduction.
    pub sustain: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Reverb topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReverbTopology {
    /// Stereo Dattorro plate topology.
    #[default]
    Plate,
    /// Eight-channel Hadamard feedback delay network for rooms and halls.
    Hall,
}

/// Stereo reverb processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverbProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Reverberation network topology.
    #[serde(default)]
    pub topology: ReverbTopology,
    /// Static pre-delay in seconds.
    pub pre_delay_seconds: f32,
    /// Decay amount.
    pub decay: f32,
    /// Damping amount.
    pub damping: f32,
    /// Wet stereo width.
    pub width: f32,
    /// Wet feedback low-cut in Hz.
    #[serde(default = "default_reverb_low_cut_hz")]
    pub low_cut_hz: f32,
    /// Early-reflection blend amount.
    #[serde(default = "default_reverb_early_reflections_mix")]
    pub early_reflections_mix: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Stereo-linked compressor processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompressorProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Compression threshold in dB.
    pub threshold_db: f32,
    /// Compression ratio.
    pub ratio: f32,
    /// Attack time in milliseconds.
    pub attack_ms: f32,
    /// Release time in milliseconds.
    pub release_ms: f32,
    /// Soft-knee width in dB.
    pub knee_db: f32,
    /// Makeup gain in dB.
    pub makeup_gain_db: f32,
    /// Dry/wet mix.
    pub mix: f32,
    /// Signal used by the detector.
    pub detector: DynamicsDetectorDefinition,
    /// Detection law of the sidechain detector.
    #[serde(default)]
    pub detection_mode: CompressorDetectionMode,
    /// RMS averaging window in milliseconds.
    #[serde(default = "default_rms_window_ms")]
    pub rms_window_ms: f32,
    /// Sidechain high-pass cutoff in Hz, or 0 for a flat sidechain.
    #[serde(default)]
    pub sidechain_hpf_hz: f32,
    /// Detector link ratio between the channels.
    #[serde(default = "default_stereo_link")]
    pub stereo_link: f32,
    /// Whether the release follows the program level.
    #[serde(default = "default_auto_release")]
    pub auto_release: bool,
}

/// Global fixed-band vocoder settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VocoderProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Analyzer attack time in milliseconds.
    pub attack_ms: f32,
    /// Analyzer release time in milliseconds.
    pub release_ms: f32,
    /// External modulator gain in decibels.
    pub modulator_gain_db: f32,
    /// Wet output gain in decibels.
    pub output_gain_db: f32,
    /// Unvoiced sibilance path amount.
    #[serde(default = "default_vocoder_unvoiced_mix")]
    pub unvoiced_mix: f32,
    /// Dry/wet mix.
    pub mix: f32,
}

/// Global amplitude-envelope transfer settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeTransferProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Envelope attack time in milliseconds.
    pub attack_ms: f32,
    /// Envelope release time in milliseconds.
    pub release_ms: f32,
    /// External input gain in decibels.
    pub input_gain_db: f32,
    /// Minimum wet gain in decibels.
    pub floor_db: f32,
    /// Dry/wet mix.
    pub mix: f32,
    /// Detection law of the external input detector.
    #[serde(default)]
    pub detection_mode: EnvelopeDetectionMode,
    /// RMS averaging window in milliseconds.
    #[serde(default = "default_rms_window_ms")]
    pub rms_window_ms: f32,
    /// Envelope curve exponent.
    #[serde(default = "default_envelope_curve")]
    pub curve: f32,
}

/// Global fixed-size streaming spectral magnitude morph settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpectralMorphProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Magnitude interpolation from carrier to external audio.
    pub morph: f32,
    /// Output gain in decibels.
    pub output_gain_db: f32,
}

/// Stereo-linked limiter processor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimiterProcessorDefinition {
    /// Stable processor identifier.
    pub id: String,
    /// Output ceiling in dBFS.
    pub ceiling_db: f32,
    /// Release time in milliseconds.
    pub release_ms: f32,
    /// Input gain in dB.
    pub input_gain_db: f32,
    /// Detector lookahead in milliseconds.
    #[serde(default = "default_limiter_lookahead_ms")]
    pub lookahead_ms: f32,
    /// Whether the detector interpolates inter-sample peaks.
    #[serde(default = "default_limiter_true_peak")]
    pub true_peak: bool,
    /// Peak hold time in milliseconds.
    #[serde(default = "default_limiter_hold_ms")]
    pub hold_ms: f32,
}

fn default_gate_lookahead_ms() -> f32 {
    2.0
}

fn default_rms_window_ms() -> f32 {
    10.0
}

fn default_stereo_link() -> f32 {
    1.0
}

fn default_auto_release() -> bool {
    true
}

fn default_envelope_curve() -> f32 {
    1.0
}

fn default_limiter_lookahead_ms() -> f32 {
    2.5
}

fn default_limiter_true_peak() -> bool {
    true
}

fn default_limiter_hold_ms() -> f32 {
    2.0
}

#[derive(Clone, Copy)]
pub(super) enum ProcessorPlacement {
    Layer,
    Voice,
    Global,
}

pub(super) fn validate_processor_chain(
    diagnostics: &mut Vec<Diagnostic>,
    base_path: &str,
    processors: &[ProcessorDefinition],
    placement: ProcessorPlacement,
) {
    let mut ids = HashSet::new();
    for (index, processor) in processors.iter().enumerate() {
        let path = format!("{base_path}[{index}]");
        let id_path = format!("{path}.id");
        if !is_component_id(processor.id()) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ProcessorIdInvalid,
                    "processor id must start with a lowercase letter and contain only lowercase letters, digits, or underscores",
                )
                .with_path(id_path.clone()),
            );
        }
        if !ids.insert(processor.id()) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ProcessorIdDuplicated,
                    "processor id must be unique within its chain",
                )
                .with_path(id_path),
            );
        }
        if !processor_allowed_at(processor, placement) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ProcessorPlacementInvalid,
                    format!(
                        "{} processor is not allowed in {} processors",
                        processor_type_name(processor),
                        placement_name(placement)
                    ),
                )
                .with_path(&path),
            );
        }
        validate_processor_values(diagnostics, &path, processor);
    }
}

fn processor_allowed_at(processor: &ProcessorDefinition, placement: ProcessorPlacement) -> bool {
    match placement {
        ProcessorPlacement::Layer => matches!(
            processor,
            ProcessorDefinition::Filter(_)
                | ProcessorDefinition::LadderFilter(_)
                | ProcessorDefinition::Drive(_)
                | ProcessorDefinition::Eq(_)
                | ProcessorDefinition::Formant(_)
                | ProcessorDefinition::Resonator(_)
                | ProcessorDefinition::Bitcrusher(_)
        ),
        ProcessorPlacement::Voice => matches!(
            processor,
            ProcessorDefinition::Filter(_)
                | ProcessorDefinition::LadderFilter(_)
                | ProcessorDefinition::Drive(_)
                | ProcessorDefinition::Eq(_)
                | ProcessorDefinition::Formant(_)
                | ProcessorDefinition::Resonator(_)
                | ProcessorDefinition::Gate(GateProcessorDefinition {
                    detector: DynamicsDetectorDefinition::SelfSignal,
                    ..
                })
                | ProcessorDefinition::TransientShaper(_)
                | ProcessorDefinition::Compressor(CompressorProcessorDefinition {
                    detector: DynamicsDetectorDefinition::SelfSignal,
                    ..
                })
                | ProcessorDefinition::Limiter(_)
        ),
        ProcessorPlacement::Global => matches!(
            processor,
            ProcessorDefinition::Filter(_)
                | ProcessorDefinition::LadderFilter(_)
                | ProcessorDefinition::Drive(_)
                | ProcessorDefinition::Eq(_)
                | ProcessorDefinition::Formant(_)
                | ProcessorDefinition::Chorus(_)
                | ProcessorDefinition::Flanger(_)
                | ProcessorDefinition::Phaser(_)
                | ProcessorDefinition::FrequencyShifter(_)
                | ProcessorDefinition::Delay(_)
                | ProcessorDefinition::Reverb(_)
                | ProcessorDefinition::Convolution(_)
                | ProcessorDefinition::Gate(_)
                | ProcessorDefinition::TransientShaper(_)
                | ProcessorDefinition::Compressor(_)
                | ProcessorDefinition::Limiter(_)
                | ProcessorDefinition::Vocoder(_)
                | ProcessorDefinition::EnvelopeTransfer(_)
                | ProcessorDefinition::SpectralMorph(_)
        ),
    }
}

fn placement_name(placement: ProcessorPlacement) -> &'static str {
    match placement {
        ProcessorPlacement::Layer => "layer",
        ProcessorPlacement::Voice => "voice",
        ProcessorPlacement::Global => "global",
    }
}

fn processor_type_name(processor: &ProcessorDefinition) -> &'static str {
    match processor {
        ProcessorDefinition::Filter(_) => "filter",
        ProcessorDefinition::LadderFilter(_) => "ladder_filter",
        ProcessorDefinition::Drive(_) => "drive",
        ProcessorDefinition::Eq(_) => "eq",
        ProcessorDefinition::Formant(_) => "formant",
        ProcessorDefinition::Resonator(_) => "resonator",
        ProcessorDefinition::Bitcrusher(_) => "bitcrusher",
        ProcessorDefinition::Chorus(_) => "chorus",
        ProcessorDefinition::Flanger(_) => "flanger",
        ProcessorDefinition::Phaser(_) => "phaser",
        ProcessorDefinition::FrequencyShifter(_) => "frequency_shifter",
        ProcessorDefinition::Delay(_) => "delay",
        ProcessorDefinition::Reverb(_) => "reverb",
        ProcessorDefinition::Convolution(_) => "convolution",
        ProcessorDefinition::Gate(_) => "gate",
        ProcessorDefinition::Vocoder(_) => "vocoder",
        ProcessorDefinition::EnvelopeTransfer(_) => "envelope_transfer",
        ProcessorDefinition::SpectralMorph(_) => "spectral_morph",
        ProcessorDefinition::TransientShaper(_) => "transient_shaper",
        ProcessorDefinition::Compressor(_) => "compressor",
        ProcessorDefinition::Limiter(_) => "limiter",
    }
}

pub(super) fn validate_processor_resource_limits(
    diagnostics: &mut Vec<Diagnostic>,
    processors: &[ProcessorDefinition],
) {
    let convolution_count = processors
        .iter()
        .filter(|processor| matches!(processor, ProcessorDefinition::Convolution(_)))
        .count();
    if convolution_count > MAX_CONVOLUTION_PROCESSORS {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::GeneratorResourceLimitExceeded,
                format!("global processors may contain at most {MAX_CONVOLUTION_PROCESSORS} convolution processors"),
            )
            .with_path("global_processors"),
        );
    }
    let delay_count = processors
        .iter()
        .filter(|processor| matches!(processor, ProcessorDefinition::Delay(_)))
        .count();
    if delay_count > MAX_DELAY_PROCESSORS {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::GeneratorResourceLimitExceeded,
                format!(
                    "global processors may contain at most {MAX_DELAY_PROCESSORS} delay processors"
                ),
            )
            .with_path("global_processors"),
        );
    }
}

#[allow(clippy::too_many_lines)]
fn validate_processor_values(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    processor: &ProcessorDefinition,
) {
    match processor {
        ProcessorDefinition::Filter(value) => {
            validate_range(
                diagnostics,
                format!("{path}.cutoff_hz"),
                value.cutoff_hz,
                FILTER_CUTOFF_HZ_MIN..=FILTER_CUTOFF_HZ_MAX,
                "cutoff_hz must be finite and between 20 and 20000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.resonance"),
                value.resonance,
                0.0..=1.0,
                "resonance must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::LadderFilter(value) => {
            validate_range(
                diagnostics,
                format!("{path}.cutoff_hz"),
                value.cutoff_hz,
                FILTER_CUTOFF_HZ_MIN..=FILTER_CUTOFF_HZ_MAX,
                "cutoff_hz must be finite and between 20 and 20000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.resonance"),
                value.resonance,
                0.0..=1.0,
                "resonance must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.drive"),
                value.drive,
                0.0..=1.0,
                "drive must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.passband_compensation"),
                value.passband_compensation,
                0.0..=1.0,
                "passband_compensation must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Drive(value) => {
            validate_range(
                diagnostics,
                format!("{path}.amount"),
                value.amount,
                0.0..=1.0,
                "amount must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.pre_high_pass_hz"),
                value.pre_high_pass_hz,
                10.0..=2_000.0,
                "pre_high_pass_hz must be finite and between 10 and 2000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.post_low_pass_hz"),
                value.post_low_pass_hz,
                1_000.0..=20_000.0,
                "post_low_pass_hz must be finite and between 1000 and 20000 Hz",
            );
        }
        ProcessorDefinition::Eq(value) => {
            validate_range(
                diagnostics,
                format!("{path}.low_frequency_hz"),
                value.low_frequency_hz,
                20.0..=500.0,
                "low_frequency_hz must be finite and between 20 and 500 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.low_gain_db"),
                value.low_gain_db,
                -24.0..=24.0,
                "low_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.mid_frequency_hz"),
                value.mid_frequency_hz,
                100.0..=12_000.0,
                "mid_frequency_hz must be finite and between 100 and 12000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.mid_gain_db"),
                value.mid_gain_db,
                -24.0..=24.0,
                "mid_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.mid_q"),
                value.mid_q,
                0.25..=8.0,
                "mid_q must be finite and between 0.25 and 8",
            );
            validate_range(
                diagnostics,
                format!("{path}.high_frequency_hz"),
                value.high_frequency_hz,
                2_000.0..=20_000.0,
                "high_frequency_hz must be finite and between 2000 and 20000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.high_gain_db"),
                value.high_gain_db,
                -24.0..=24.0,
                "high_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.low_q"),
                value.low_q,
                0.25..=4.0,
                "low_q must be finite and between 0.25 and 4",
            );
            validate_range(
                diagnostics,
                format!("{path}.high_q"),
                value.high_q,
                0.25..=4.0,
                "high_q must be finite and between 0.25 and 4",
            );
            if let Some(high_pass_hz) = value.high_pass_hz {
                validate_range(
                    diagnostics,
                    format!("{path}.high_pass_hz"),
                    high_pass_hz,
                    10.0..=20_000.0,
                    "high_pass_hz must be finite and between 10 and 20000 Hz",
                );
            }
            if let Some(low_pass_hz) = value.low_pass_hz {
                validate_range(
                    diagnostics,
                    format!("{path}.low_pass_hz"),
                    low_pass_hz,
                    20.0..=20_000.0,
                    "low_pass_hz must be finite and between 20 and 20000 Hz",
                );
            }
            if value.low_frequency_hz >= value.mid_frequency_hz
                || value.mid_frequency_hz >= value.high_frequency_hz
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ValueOutOfRange,
                        "EQ frequencies must be strictly ordered from low to high",
                    )
                    .with_path(path),
                );
            }
        }
        ProcessorDefinition::Formant(value) => {
            validate_range(
                diagnostics,
                format!("{path}.vowel_position"),
                value.vowel_position,
                FORMANT_VOWEL_POSITION.min..=FORMANT_VOWEL_POSITION.max,
                "vowel_position must be finite and between 0 and 1",
            );
            super::validate_pitch_ratio(
                diagnostics,
                format!("{path}.formant_shift_cents"),
                value.formant_shift_cents,
            );
            validate_range(
                diagnostics,
                format!("{path}.throat"),
                value.throat,
                FORMANT_THROAT.min..=FORMANT_THROAT.max,
                "throat must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            validate_formant_profiles(diagnostics, &format!("{path}.profiles"), &value.profiles);
        }
        ProcessorDefinition::Resonator(value) => {
            validate_range(
                diagnostics,
                format!("{path}.frequency_hz"),
                value.frequency_hz,
                40.0..=12_000.0,
                "frequency_hz must be finite and between 40 and 12000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.decay_seconds"),
                value.decay_seconds,
                0.02..=10.0,
                "decay_seconds must be finite and between 0.02 and 10 seconds",
            );
            validate_range(
                diagnostics,
                format!("{path}.damping"),
                value.damping,
                0.0..=1.0,
                "damping must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Bitcrusher(value) => {
            validate_range(
                diagnostics,
                format!("{path}.bit_depth"),
                value.bit_depth,
                1.0..=16.0,
                "bit_depth must be finite and between 1 and 16",
            );
            validate_range(
                diagnostics,
                format!("{path}.sample_rate_ratio"),
                value.sample_rate_ratio,
                0.01..=1.0,
                "sample_rate_ratio must be finite and between 0.01 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            if let Some(post_filter_hz) = value.post_filter_hz {
                validate_range(
                    diagnostics,
                    format!("{path}.post_filter_hz"),
                    post_filter_hz,
                    500.0..=20_000.0,
                    "post_filter_hz must be finite and between 500 and 20000 Hz",
                );
            }
        }
        ProcessorDefinition::Chorus(value) => {
            validate_chorus_values(
                diagnostics,
                path,
                value.delay_ms,
                value.rate_hz,
                value.depth,
                value.feedback,
                value.width,
                value.mix,
                5.0..=30.0,
                0.01..=8.0,
                0.0..=0.85,
            );
        }
        ProcessorDefinition::Flanger(value) => {
            validate_chorus_values(
                diagnostics,
                path,
                value.delay_ms,
                value.rate_hz,
                value.depth,
                value.feedback,
                value.width,
                value.mix,
                0.5..=10.0,
                0.01..=10.0,
                -0.95..=0.95,
            );
        }
        ProcessorDefinition::Phaser(value) => {
            if !matches!(value.stages, 2 | 4 | 6 | 8) {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ValueOutOfRange,
                        "stages must be one of 2, 4, 6, or 8",
                    )
                    .with_path(format!("{path}.stages")),
                );
            }
            validate_range(
                diagnostics,
                format!("{path}.center_hz"),
                value.center_hz,
                100.0..=5_000.0,
                "center_hz must be finite and between 100 and 5000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.sweep_octaves"),
                value.sweep_octaves,
                0.25..=6.0,
                "sweep_octaves must be finite and between 0.25 and 6 octaves",
            );
            validate_range(
                diagnostics,
                format!("{path}.rate_hz"),
                value.rate_hz,
                0.01..=8.0,
                "rate_hz must be finite and between 0.01 and 8 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.depth"),
                value.depth,
                0.0..=1.0,
                "depth must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.feedback"),
                value.feedback,
                -0.9..=0.9,
                "feedback must be finite and between -0.9 and 0.9",
            );
            validate_range(
                diagnostics,
                format!("{path}.width"),
                value.width,
                0.0..=1.0,
                "width must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::FrequencyShifter(value) => {
            validate_range(
                diagnostics,
                format!("{path}.shift_hz"),
                value.shift_hz,
                -5_000.0..=5_000.0,
                "shift_hz must be finite and between -5000 and 5000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Delay(value) => {
            validate_range(
                diagnostics,
                format!("{path}.time.value"),
                value.time.value,
                match value.time.unit {
                    DelayTimeUnit::Seconds => 0.001..=8.0,
                    DelayTimeUnit::Beats => 0.015_625..=2.0,
                },
                "delay time must be finite and within the supported range",
            );
            validate_range(
                diagnostics,
                format!("{path}.feedback"),
                value.feedback,
                0.0..=0.95,
                "feedback must be finite and between 0 and 0.95",
            );
            validate_range(
                diagnostics,
                format!("{path}.low_pass_hz"),
                value.low_pass_hz,
                200.0..=20_000.0,
                "low_pass_hz must be finite and between 200 and 20000 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.high_pass_hz"),
                value.high_pass_hz,
                20.0..=2_000.0,
                "high_pass_hz must be finite and between 20 and 2000 Hz",
            );
            if value.low_pass_hz.is_finite()
                && value.high_pass_hz.is_finite()
                && value.low_pass_hz <= value.high_pass_hz
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ValueOutOfRange,
                        "low_pass_hz must be greater than high_pass_hz",
                    )
                    .with_path(format!("{path}.low_pass_hz")),
                );
            }
            validate_range(
                diagnostics,
                format!("{path}.drive"),
                value.drive,
                0.0..=1.0,
                "drive must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.modulation"),
                value.modulation,
                0.0..=1.0,
                "modulation must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            if value.taps.len() > MAX_DELAY_TAPS {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::GeneratorResourceLimitExceeded,
                        format!("delay taps must contain at most {MAX_DELAY_TAPS} entries"),
                    )
                    .with_path(format!("{path}.taps")),
                );
            }
            for (index, tap) in value.taps.iter().enumerate() {
                validate_range(
                    diagnostics,
                    format!("{path}.taps[{index}].time.value"),
                    tap.time.value,
                    match tap.time.unit {
                        DelayTimeUnit::Seconds => 0.001..=8.0,
                        DelayTimeUnit::Beats => 0.015_625..=2.0,
                    },
                    "delay tap time must be finite and within the supported range",
                );
                validate_range(
                    diagnostics,
                    format!("{path}.taps[{index}].gain_db"),
                    tap.gain_db,
                    -24.0..=0.0,
                    "delay tap gain must be finite and between -24 and 0 dB",
                );
            }
        }
        ProcessorDefinition::Reverb(value) => {
            validate_range(
                diagnostics,
                format!("{path}.pre_delay_seconds"),
                value.pre_delay_seconds,
                0.0..=0.2,
                "pre_delay_seconds must be finite and between 0 and 0.2 seconds",
            );
            validate_range(
                diagnostics,
                format!("{path}.decay"),
                value.decay,
                0.0..=0.98,
                "decay must be finite and between 0 and 0.98",
            );
            validate_range(
                diagnostics,
                format!("{path}.damping"),
                value.damping,
                0.0..=1.0,
                "damping must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.width"),
                value.width,
                0.0..=1.0,
                "width must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.low_cut_hz"),
                value.low_cut_hz,
                20.0..=500.0,
                "low_cut_hz must be finite and between 20 and 500 Hz",
            );
            validate_range(
                diagnostics,
                format!("{path}.early_reflections_mix"),
                value.early_reflections_mix,
                0.0..=1.0,
                "early_reflections_mix must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Convolution(value) => {
            validate_range(
                diagnostics,
                format!("{path}.gain_db"),
                value.gain_db,
                -24.0..=24.0,
                "gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            if value.ir.path.trim().is_empty() {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::RequiredFieldMissing,
                        "convolution IR path must not be empty",
                    )
                    .with_path(format!("{path}.ir.path")),
                );
            }
        }
        ProcessorDefinition::Gate(value) => {
            validate_range(
                diagnostics,
                format!("{path}.threshold_db"),
                value.threshold_db,
                -80.0..=0.0,
                "threshold_db must be finite and between -80 and 0 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.hysteresis_db"),
                value.hysteresis_db,
                0.0..=12.0,
                "hysteresis_db must be finite and between 0 and 12 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.attack_ms"),
                value.attack_ms,
                0.1..=100.0,
                "attack_ms must be finite and between 0.1 and 100 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.hold_ms"),
                value.hold_ms,
                0.0..=500.0,
                "hold_ms must be finite and between 0 and 500 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.release_ms"),
                value.release_ms,
                5.0..=2_000.0,
                "release_ms must be finite and between 5 and 2000 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.range_db"),
                value.range_db,
                -96.0..=0.0,
                "range_db must be finite and between -96 and 0 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.lookahead_ms"),
                value.lookahead_ms,
                0.0..=3.0,
                "lookahead_ms must be finite and between 0 and 3 ms",
            );
        }
        ProcessorDefinition::Vocoder(value) => {
            validate_range(
                diagnostics,
                format!("{path}.attack_ms"),
                value.attack_ms,
                0.1..=100.0,
                "attack_ms must be finite and between 0.1 and 100 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.release_ms"),
                value.release_ms,
                5.0..=1_000.0,
                "release_ms must be finite and between 5 and 1000 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.modulator_gain_db"),
                value.modulator_gain_db,
                -24.0..=24.0,
                "modulator_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.output_gain_db"),
                value.output_gain_db,
                -24.0..=24.0,
                "output_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.unvoiced_mix"),
                value.unvoiced_mix,
                0.0..=1.0,
                "unvoiced_mix must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::EnvelopeTransfer(value) => {
            validate_range(
                diagnostics,
                format!("{path}.attack_ms"),
                value.attack_ms,
                0.1..=200.0,
                "attack_ms must be finite and between 0.1 and 200 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.release_ms"),
                value.release_ms,
                1.0..=2_000.0,
                "release_ms must be finite and between 1 and 2000 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.input_gain_db"),
                value.input_gain_db,
                -24.0..=24.0,
                "input_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.floor_db"),
                value.floor_db,
                -96.0..=0.0,
                "floor_db must be finite and between -96 and 0 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.rms_window_ms"),
                value.rms_window_ms,
                1.0..=50.0,
                "rms_window_ms must be finite and between 1 and 50 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.curve"),
                value.curve,
                0.25..=4.0,
                "curve must be finite and between 0.25 and 4",
            );
        }
        ProcessorDefinition::SpectralMorph(value) => {
            validate_range(
                diagnostics,
                format!("{path}.morph"),
                value.morph,
                0.0..=1.0,
                "morph must be finite and between 0 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.output_gain_db"),
                value.output_gain_db,
                -24.0..=24.0,
                "output_gain_db must be finite and between -24 and 24 dB",
            );
        }
        ProcessorDefinition::TransientShaper(value) => {
            validate_range(
                diagnostics,
                format!("{path}.attack"),
                value.attack,
                -1.0..=1.0,
                "attack must be finite and between -1 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.sustain"),
                value.sustain,
                -1.0..=1.0,
                "sustain must be finite and between -1 and 1",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Compressor(value) => {
            validate_range(
                diagnostics,
                format!("{path}.threshold_db"),
                value.threshold_db,
                -60.0..=0.0,
                "threshold_db must be finite and between -60 and 0 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.ratio"),
                value.ratio,
                1.0..=20.0,
                "ratio must be finite and between 1 and 20",
            );
            validate_range(
                diagnostics,
                format!("{path}.attack_ms"),
                value.attack_ms,
                0.1..=200.0,
                "attack_ms must be finite and between 0.1 and 200 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.release_ms"),
                value.release_ms,
                5.0..=2_000.0,
                "release_ms must be finite and between 5 and 2000 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.knee_db"),
                value.knee_db,
                0.0..=24.0,
                "knee_db must be finite and between 0 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.makeup_gain_db"),
                value.makeup_gain_db,
                -12.0..=24.0,
                "makeup_gain_db must be finite and between -12 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.mix"),
                value.mix,
                0.0..=1.0,
                "mix must be finite and between 0 and 1",
            );
            if !(value.sidechain_hpf_hz.is_finite()
                && (value.sidechain_hpf_hz == 0.0
                    || (20.0..=250.0).contains(&value.sidechain_hpf_hz)))
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ValueOutOfRange,
                        "sidechain_hpf_hz must be 0 or between 20 and 250 Hz",
                    )
                    .with_path(format!("{path}.sidechain_hpf_hz")),
                );
            }
            validate_range(
                diagnostics,
                format!("{path}.rms_window_ms"),
                value.rms_window_ms,
                1.0..=50.0,
                "rms_window_ms must be finite and between 1 and 50 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.stereo_link"),
                value.stereo_link,
                0.0..=1.0,
                "stereo_link must be finite and between 0 and 1",
            );
        }
        ProcessorDefinition::Limiter(value) => {
            validate_range(
                diagnostics,
                format!("{path}.ceiling_db"),
                value.ceiling_db,
                -12.0..=0.0,
                "ceiling_db must be finite and between -12 and 0 dBFS",
            );
            validate_range(
                diagnostics,
                format!("{path}.release_ms"),
                value.release_ms,
                5.0..=1_000.0,
                "release_ms must be finite and between 5 and 1000 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.input_gain_db"),
                value.input_gain_db,
                -24.0..=24.0,
                "input_gain_db must be finite and between -24 and 24 dB",
            );
            validate_range(
                diagnostics,
                format!("{path}.lookahead_ms"),
                value.lookahead_ms,
                1.0..=5.0,
                "lookahead_ms must be finite and between 1 and 5 ms",
            );
            validate_range(
                diagnostics,
                format!("{path}.hold_ms"),
                value.hold_ms,
                0.0..=20.0,
                "hold_ms must be finite and between 0 and 20 ms",
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_chorus_values(
    diagnostics: &mut Vec<Diagnostic>,
    path: &str,
    delay_ms: f32,
    rate_hz: f32,
    depth: f32,
    feedback: f32,
    width: f32,
    mix: f32,
    delay_range: std::ops::RangeInclusive<f32>,
    rate_range: std::ops::RangeInclusive<f32>,
    feedback_range: std::ops::RangeInclusive<f32>,
) {
    validate_range(
        diagnostics,
        format!("{path}.delay_ms"),
        delay_ms,
        delay_range,
        "delay_ms is outside its supported range",
    );
    validate_range(
        diagnostics,
        format!("{path}.rate_hz"),
        rate_hz,
        rate_range,
        "rate_hz is outside its supported range",
    );
    validate_range(
        diagnostics,
        format!("{path}.depth"),
        depth,
        0.0..=1.0,
        "depth must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{path}.feedback"),
        feedback,
        feedback_range,
        "feedback is outside its supported range",
    );
    validate_range(
        diagnostics,
        format!("{path}.width"),
        width,
        0.0..=1.0,
        "width must be finite and between 0 and 1",
    );
    validate_range(
        diagnostics,
        format!("{path}.mix"),
        mix,
        0.0..=1.0,
        "mix must be finite and between 0 and 1",
    );
}

#[cfg(test)]
mod tests {
    use crate::definition::tests::definition;
    use crate::definition::{
        CompressorProcessorDefinition, DynamicsDetectorDefinition,
        EnvelopeTransferProcessorDefinition, ExternalAudioChannels, ExternalAudioInputDefinition,
        FormantBandDefinition, FormantProcessorDefinition, FormantProfileDefinition,
        GateProcessorDefinition, InstrumentDefinition, LadderFilterProcessorDefinition,
        LimiterProcessorDefinition, TransientShaperProcessorDefinition,
    };
    use crate::diagnostics::DiagnosticCode;

    fn extended_formant_profile() -> FormantProfileDefinition {
        FormantProfileDefinition {
            id: "a".to_owned(),
            formants: [800.0, 1_200.0, 2_400.0, 3_600.0, 4_800.0]
                .into_iter()
                .map(|frequency_hz| FormantBandDefinition {
                    frequency_hz,
                    bandwidth_hz: 80.0,
                    gain_db: 0.0,
                })
                .collect(),
        }
    }

    fn extended_definition() -> InstrumentDefinition {
        let mut value = definition();
        value.layers[0].processors = vec![
            ProcessorDefinition::LadderFilter(LadderFilterProcessorDefinition {
                id: "ladder".to_owned(),
                cutoff_hz: 850.0,
                resonance: 0.7,
                drive: 0.3,
                passband_compensation: 0.5,
                oversampling: crate::definition::OversamplingModeDefinition::default(),
            }),
            ProcessorDefinition::Formant(FormantProcessorDefinition {
                id: "vowel".to_owned(),
                vowel_position: 0.25,
                formant_shift_cents: -120.0,
                throat: 0.55,
                profiles: vec![extended_formant_profile()],
                mix: 0.65,
                topology: FormantTopologyDefinition::default(),
            }),
        ];
        value.voice_processors = vec![
            ProcessorDefinition::Gate(GateProcessorDefinition {
                id: "gate".to_owned(),
                threshold_db: -35.0,
                hysteresis_db: 4.0,
                attack_ms: 2.0,
                hold_ms: 35.0,
                release_ms: 90.0,
                range_db: -72.0,
                detector: crate::definition::DynamicsDetectorDefinition::SelfSignal,
                lookahead_ms: 2.0,
            }),
            ProcessorDefinition::TransientShaper(TransientShaperProcessorDefinition {
                id: "shape".to_owned(),
                attack: 0.5,
                sustain: -0.3,
                mix: 1.0,
            }),
        ];
        value.global_processors = vec![
            ProcessorDefinition::FrequencyShifter(FrequencyShifterProcessorDefinition {
                id: "shift".to_owned(),
                shift_hz: 420.0,
                stereo_mode: crate::definition::FrequencyShifterStereoMode::Linked,
                mix: 0.7,
            }),
            ProcessorDefinition::Convolution(ConvolutionProcessorDefinition {
                id: "body".to_owned(),
                ir: AssetReference {
                    path: "assets/body.wav".to_owned(),
                    sha256: None,
                },
                gain_db: -3.0,
                mix: 0.45,
            }),
            ProcessorDefinition::Delay(DelayProcessorDefinition {
                id: "echo".to_owned(),
                time: DelayTimeDefinition {
                    value: 0.75,
                    unit: DelayTimeUnit::Beats,
                },
                feedback_mode: DelayFeedbackMode::PingPong,
                feedback: 0.45,
                taps: vec![DelayTapDefinition {
                    time: DelayTimeDefinition {
                        value: 1.5,
                        unit: DelayTimeUnit::Beats,
                    },
                    gain_db: -7.0,
                }],
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.35,
            }),
        ];

        value
    }

    fn seconds_delay(id: &str) -> ProcessorDefinition {
        ProcessorDefinition::Delay(DelayProcessorDefinition {
            id: id.to_owned(),
            time: DelayTimeDefinition {
                value: 0.25,
                unit: DelayTimeUnit::Seconds,
            },
            feedback_mode: DelayFeedbackMode::Stereo,
            feedback: 0.25,
            taps: Vec::new(),
            low_pass_hz: 12_000.0,
            high_pass_hz: 80.0,
            drive: 0.0,
            modulation: 0.0,
            mix: 0.25,
        })
    }

    fn convolution_processor(id: &str) -> ProcessorDefinition {
        ProcessorDefinition::Convolution(ConvolutionProcessorDefinition {
            id: id.to_owned(),
            ir: AssetReference {
                path: "assets/body.wav".to_owned(),
                sha256: None,
            },
            gain_db: 0.0,
            mix: 0.5,
        })
    }
    use super::{
        AssetReference, ConvolutionProcessorDefinition, DelayFeedbackMode,
        DelayProcessorDefinition, DelayTapDefinition, DelayTimeDefinition, DelayTimeUnit,
        DriveProcessorDefinition, FilterModeDefinition, FilterProcessorDefinition,
        FormantTopologyDefinition, FrequencyShifterProcessorDefinition, ProcessorDefinition,
        ReverbProcessorDefinition,
    };

    #[test]
    fn processor_validation_rejects_duplicate_ids_and_invalid_placement() {
        let mut value = definition();
        value.layers[0].processors = vec![
            ProcessorDefinition::Drive(DriveProcessorDefinition {
                id: "drive".to_owned(),
                amount: 0.2,
                mix: 0.4,
                topology: crate::definition::DriveTopologyDefinition::default(),
                oversampling: crate::definition::OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            }),
            ProcessorDefinition::Delay(DelayProcessorDefinition {
                id: "echo".to_owned(),
                time: DelayTimeDefinition {
                    value: 0.2,
                    unit: DelayTimeUnit::Seconds,
                },
                feedback_mode: DelayFeedbackMode::Stereo,
                feedback: 0.3,
                taps: vec![],
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.2,
            }),
        ];
        value.voice_processors = vec![
            ProcessorDefinition::Filter(FilterProcessorDefinition {
                id: "tone".to_owned(),
                mode: FilterModeDefinition::LowPass,
                cutoff_hz: 1_000.0,
                resonance: 0.1,
            }),
            ProcessorDefinition::Drive(DriveProcessorDefinition {
                id: "tone".to_owned(),
                amount: 0.2,
                mix: 0.4,
                topology: crate::definition::DriveTopologyDefinition::default(),
                oversampling: crate::definition::OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            }),
        ];

        let diagnostics = value.validate();

        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ProcessorPlacementInvalid
                && diagnostic.path.as_deref() == Some("layers[0].processors[1]")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ProcessorIdDuplicated
                && diagnostic.path.as_deref() == Some("voice_processors[1].id")
        }));
    }

    #[test]
    fn delay_rejects_equal_low_and_high_pass_cutoffs() {
        let mut value = definition();
        let ProcessorDefinition::Delay(mut delay) = seconds_delay("echo") else {
            unreachable!("test helper returns a delay");
        };
        delay.low_pass_hz = 1_000.0;
        delay.high_pass_hz = 1_000.0;
        value.global_processors = vec![ProcessorDefinition::Delay(delay)];

        let diagnostics = value.validate();

        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ValueOutOfRange
                && diagnostic.path.as_deref() == Some("global_processors[0].low_pass_hz")
        }));
    }

    #[test]
    fn processor_validation_rejects_invalid_ids_and_values() {
        let mut value = definition();
        value.global_processors = vec![ProcessorDefinition::Reverb(ReverbProcessorDefinition {
            id: "Space".to_owned(),
            pre_delay_seconds: 0.3,
            decay: 1.0,
            damping: 0.5,
            width: 0.5,
            topology: crate::definition::ReverbTopology::Plate,
            low_cut_hz: 100.0,
            early_reflections_mix: 0.25,
            mix: 0.5,
        })];

        let diagnostics = value.validate();

        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ProcessorIdInvalid
                && diagnostic.path.as_deref() == Some("global_processors[0].id")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ValueOutOfRange
                && diagnostic.path.as_deref() == Some("global_processors[0].pre_delay_seconds")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ValueOutOfRange
                && diagnostic.path.as_deref() == Some("global_processors[0].decay")
        }));
    }

    #[test]
    fn extended_processors_use_the_declared_placement_matrix() {
        let value = extended_definition();
        assert_eq!(value.validate(), Vec::new());

        let mut invalid_layer = value.clone();
        invalid_layer.layers[0]
            .processors
            .push(ProcessorDefinition::FrequencyShifter(
                FrequencyShifterProcessorDefinition {
                    id: "invalid_shift".to_owned(),
                    shift_hz: 100.0,
                    stereo_mode: crate::definition::FrequencyShifterStereoMode::Linked,
                    mix: 0.5,
                },
            ));
        let diagnostics = invalid_layer.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ProcessorPlacementInvalid
                && diagnostic.path.as_deref() == Some("layers[0].processors[2]")
        }));

        let mut invalid_voice = value;
        invalid_voice
            .voice_processors
            .push(ProcessorDefinition::Convolution(
                ConvolutionProcessorDefinition {
                    id: "invalid_body".to_owned(),
                    ir: AssetReference {
                        path: "assets/body.wav".to_owned(),
                        sha256: None,
                    },
                    gain_db: 0.0,
                    mix: 0.5,
                },
            ));
        let diagnostics = invalid_voice.validate();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::ProcessorPlacementInvalid
                && diagnostic.path.as_deref() == Some("voice_processors[2]")
        }));
    }

    #[test]
    fn processor_resource_limits_are_validation_errors() {
        let mut delays = definition();
        delays.global_processors = (0..5)
            .map(|index| seconds_delay(&format!("delay_{index}")))
            .collect();
        assert!(delays.validate().iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::GeneratorResourceLimitExceeded
                && diagnostic.path.as_deref() == Some("global_processors")
        }));

        let mut taps = definition();
        let ProcessorDefinition::Delay(delay) = seconds_delay("taps") else {
            unreachable!("test helper returns a delay");
        };
        taps.global_processors = vec![ProcessorDefinition::Delay(DelayProcessorDefinition {
            taps: [
                (0.1, 0.0),
                (0.11, -1.0),
                (0.12, -2.0),
                (0.13, -3.0),
                (0.14, -4.0),
                (0.15, -5.0),
                (0.16, -6.0),
                (0.17, -7.0),
                (0.18, -8.0),
            ]
            .into_iter()
            .map(|(value, gain_db)| DelayTapDefinition {
                time: DelayTimeDefinition {
                    value,
                    unit: DelayTimeUnit::Seconds,
                },
                gain_db,
            })
            .collect(),
            ..delay
        })];
        assert!(taps.validate().iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::GeneratorResourceLimitExceeded
                && diagnostic.path.as_deref() == Some("global_processors[0].taps")
        }));

        let mut convolutions = definition();
        convolutions.global_processors = (0..3)
            .map(|index| convolution_processor(&format!("body_{index}")))
            .collect();
        assert!(convolutions.validate().iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::GeneratorResourceLimitExceeded
                && diagnostic.path.as_deref() == Some("global_processors")
        }));
    }

    #[test]
    fn dynamics_validation_rejects_out_of_range_fields() {
        let mut value = definition();
        value.external_audio = Some(ExternalAudioInputDefinition {
            channels: ExternalAudioChannels::Mono,
        });
        value.voice_processors = vec![ProcessorDefinition::Gate(GateProcessorDefinition {
            id: "gate".to_owned(),
            threshold_db: -40.0,
            hysteresis_db: 3.0,
            attack_ms: 2.0,
            hold_ms: 40.0,
            release_ms: 120.0,
            range_db: -24.0,
            detector: DynamicsDetectorDefinition::SelfSignal,
            lookahead_ms: 4.0,
        })];
        value.global_processors = vec![
            ProcessorDefinition::Compressor(CompressorProcessorDefinition {
                id: "glue".to_owned(),
                threshold_db: -24.0,
                ratio: 4.0,
                attack_ms: 10.0,
                release_ms: 120.0,
                knee_db: 6.0,
                makeup_gain_db: 0.0,
                mix: 1.0,
                detector: DynamicsDetectorDefinition::SelfSignal,
                detection_mode: crate::definition::CompressorDetectionMode::Rms,
                rms_window_ms: 60.0,
                sidechain_hpf_hz: 10.0,
                stereo_link: 1.5,
                auto_release: true,
            }),
            ProcessorDefinition::Limiter(LimiterProcessorDefinition {
                id: "ceiling".to_owned(),
                ceiling_db: -1.0,
                release_ms: 80.0,
                input_gain_db: 0.0,
                lookahead_ms: 0.5,
                true_peak: true,
                hold_ms: 30.0,
            }),
            ProcessorDefinition::EnvelopeTransfer(EnvelopeTransferProcessorDefinition {
                id: "transfer".to_owned(),
                attack_ms: 4.0,
                release_ms: 80.0,
                input_gain_db: 0.0,
                floor_db: -48.0,
                mix: 1.0,
                detection_mode: crate::definition::EnvelopeDetectionMode::Peak,
                rms_window_ms: 0.5,
                curve: 0.1,
            }),
        ];

        let diagnostics = value.validate();

        for path in [
            "voice_processors[0].lookahead_ms",
            "global_processors[0].rms_window_ms",
            "global_processors[0].sidechain_hpf_hz",
            "global_processors[0].stereo_link",
            "global_processors[1].lookahead_ms",
            "global_processors[1].hold_ms",
            "global_processors[2].rms_window_ms",
            "global_processors[2].curve",
        ] {
            assert!(
                diagnostics.iter().any(|diagnostic| diagnostic.code
                    == DiagnosticCode::ValueOutOfRange
                    && diagnostic.path.as_deref() == Some(path)),
                "missing diagnostic for {path}"
            );
        }
    }

    #[test]
    fn dynamics_fields_default_when_omitted() {
        let resolved = |value: serde_json::Value| {
            let processor: ProcessorDefinition =
                serde_json::from_value(value).expect("processor without dynamics fields parses");
            serde_json::to_value(processor).expect("processor serializes")
        };

        let limiter = resolved(serde_json::json!({
            "type": "limiter",
            "id": "ceiling",
            "ceiling_db": -1.0,
            "release_ms": 80.0,
            "input_gain_db": 0.0,
        }));
        assert_eq!(limiter["lookahead_ms"], serde_json::json!(2.5));
        assert_eq!(limiter["true_peak"], serde_json::json!(true));
        assert_eq!(limiter["hold_ms"], serde_json::json!(2.0));

        let gate = resolved(serde_json::json!({
            "type": "gate",
            "id": "gate",
            "threshold_db": -40.0,
            "hysteresis_db": 3.0,
            "attack_ms": 2.0,
            "hold_ms": 40.0,
            "release_ms": 120.0,
            "range_db": -24.0,
            "detector": "self_signal",
        }));
        assert_eq!(gate["lookahead_ms"], serde_json::json!(2.0));

        let compressor = resolved(serde_json::json!({
            "type": "compressor",
            "id": "glue",
            "threshold_db": -24.0,
            "ratio": 4.0,
            "attack_ms": 10.0,
            "release_ms": 120.0,
            "knee_db": 6.0,
            "makeup_gain_db": 0.0,
            "mix": 1.0,
            "detector": "self_signal",
        }));
        assert_eq!(compressor["detection_mode"], serde_json::json!("peak"));
        assert_eq!(compressor["rms_window_ms"], serde_json::json!(10.0));
        assert_eq!(compressor["sidechain_hpf_hz"], serde_json::json!(0.0));
        assert_eq!(compressor["stereo_link"], serde_json::json!(1.0));
        assert_eq!(compressor["auto_release"], serde_json::json!(true));

        let transfer = resolved(serde_json::json!({
            "type": "envelope_transfer",
            "id": "transfer",
            "attack_ms": 4.0,
            "release_ms": 80.0,
            "input_gain_db": 0.0,
            "floor_db": -48.0,
            "mix": 1.0,
        }));
        assert_eq!(transfer["detection_mode"], serde_json::json!("peak"));
        assert_eq!(transfer["rms_window_ms"], serde_json::json!(10.0));
        assert_eq!(transfer["curve"], serde_json::json!(1.0));
    }

    #[test]
    fn serde_rejects_unknown_processor_fields() {
        let mut value = serde_json::to_value(definition()).expect("definition serializes");
        value["voice_processors"] = serde_json::json!([{
            "type": "filter",
            "id": "tone",
            "cutoff_hz": 1_000.0,
            "resonance": 0.1,
            "unexpected": true,
        }]);

        let parsed = serde_json::from_value::<InstrumentDefinition>(value);

        assert!(parsed.is_err());
    }
}
