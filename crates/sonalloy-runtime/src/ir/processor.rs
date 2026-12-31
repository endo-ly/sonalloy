use std::sync::Arc;

use sonalloy_schema::definition::{
    DelayFeedbackMode, DriveTopologyDefinition, EqSlopeDefinition, FilterModeDefinition,
    FormantTopologyDefinition, FrequencyShifterStereoMode, OversamplingModeDefinition,
};
use sonalloy_schema::parameter::ParameterHandle;

use crate::dsp::{SvfCoefficients, SvfMode};

use super::SPECTRAL_MORPH_LATENCY_FRAMES;
use super::convolution::PreparedConvolutionIr;
use super::generator::CompiledFormantProfile;

/// Parameter handles used by a filter processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledFilterParameters {
    /// Cutoff handle.
    pub cutoff: ParameterHandle,
    /// Resonance handle.
    pub resonance: ParameterHandle,
}

/// Compiled filter processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledFilterProcessor {
    /// Selected filter output mode.
    pub mode: FilterModeDefinition,
    /// Runtime parameter bindings.
    pub parameters: CompiledFilterParameters,
    /// Safe DSP cutoff upper bound for this process sample rate.
    pub effective_max_cutoff_hz: f32,
}

/// Compiled drive processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledDriveProcessor {
    /// Amount handle.
    pub amount: ParameterHandle,
    /// Mix handle.
    pub mix: ParameterHandle,
    /// Nonlinear transfer curve.
    pub topology: DriveTopologyDefinition,
    /// Oversampling applied by the nonlinear stage.
    pub oversampling: OversamplingModeDefinition,
    /// High-pass cutoff applied before the nonlinear stage.
    pub pre_high_pass_hz: f32,
    /// Low-pass cutoff applied after the nonlinear stage.
    pub post_low_pass_hz: f32,
}

/// Dynamic parameter handles used by a three-band equalizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledEqParameters {
    /// Low-shelf gain handle.
    pub low_gain_db: ParameterHandle,
    /// Low-shelf Q handle.
    pub low_q: ParameterHandle,
    /// Mid peaking gain handle.
    pub mid_gain_db: ParameterHandle,
    /// High-shelf gain handle.
    pub high_gain_db: ParameterHandle,
    /// High-shelf Q handle.
    pub high_q: ParameterHandle,
}

/// Compiled three-band equalizer processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledEqProcessor {
    /// Low-shelf midpoint.
    pub low_frequency_hz: f32,
    /// Mid peaking center frequency.
    pub mid_frequency_hz: f32,
    /// Mid peaking Q factor.
    pub mid_q: f32,
    /// High-shelf midpoint.
    pub high_frequency_hz: f32,
    /// High-pass cutoff applied before the shelves.
    pub high_pass_hz: Option<f32>,
    /// High-pass slope.
    pub high_pass_slope: EqSlopeDefinition,
    /// Low-pass cutoff applied after the shelves.
    pub low_pass_hz: Option<f32>,
    /// Low-pass slope.
    pub low_pass_slope: EqSlopeDefinition,
    /// Dynamic gain and Q bindings.
    pub parameters: CompiledEqParameters,
}

/// Dynamic parameter handles used by a tuned resonator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledResonatorParameters {
    /// Resonance frequency handle.
    pub frequency_hz: ParameterHandle,
    /// Decay time handle.
    pub decay_seconds: ParameterHandle,
    /// Damping handle.
    pub damping: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled tuned resonator processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledResonatorProcessor {
    /// Dynamic parameter bindings.
    pub parameters: CompiledResonatorParameters,
    /// Maximum delay-line length in frames.
    pub max_delay_frames: usize,
    /// Process sample rate.
    pub sample_rate: f32,
}

/// Dynamic parameter handles used by a bitcrusher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledBitcrusherParameters {
    /// Quantizer bit-depth handle.
    pub bit_depth: ParameterHandle,
    /// Sample-rate ratio handle.
    pub sample_rate_ratio: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled bitcrusher processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledBitcrusherProcessor {
    /// Dynamic parameter bindings.
    pub parameters: CompiledBitcrusherParameters,
    /// Whether TPDF dither is applied before quantization.
    pub dither: bool,
    /// Optional reconstruction low-pass cutoff.
    pub post_filter_hz: Option<f32>,
}

/// Dynamic parameter handles used by a ladder filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledLadderFilterParameters {
    /// Cutoff handle.
    pub cutoff: ParameterHandle,
    /// Resonance handle.
    pub resonance: ParameterHandle,
    /// Drive handle.
    pub drive: ParameterHandle,
}

/// Compiled ladder filter processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledLadderFilterProcessor {
    /// Dynamic parameter bindings.
    pub parameters: CompiledLadderFilterParameters,
    /// Process-rate-specific safe cutoff maximum.
    pub effective_max_cutoff_hz: f32,
    /// Passband gain compensation applied with the resonance feedback.
    pub passband_compensation: f32,
    /// Oversampling applied by the nonlinear filter core.
    pub oversampling: OversamplingModeDefinition,
}

/// Dynamic parameter handles used by a formant processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledFormantProcessorParameters {
    /// Vowel position handle.
    pub vowel_position: ParameterHandle,
    /// Formant shift handle.
    pub formant_shift: ParameterHandle,
    /// Throat handle.
    pub throat: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled formant processor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledFormantProcessor {
    /// Interpolated profile source data.
    pub profiles: Box<[CompiledFormantProfile]>,
    /// Dynamic parameter bindings.
    pub parameters: CompiledFormantProcessorParameters,
    /// Band-pass ordering used by the filter bank.
    pub topology: FormantTopologyDefinition,
}

/// Dynamic parameter handles used by a frequency shifter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledFrequencyShifterParameters {
    /// Frequency shift handle.
    pub shift_hz: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled frequency shifter processor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledFrequencyShifterProcessor {
    /// Dynamic parameter bindings.
    pub parameters: CompiledFrequencyShifterParameters,
    /// Stereo shift direction.
    pub stereo_mode: FrequencyShifterStereoMode,
    /// Fixed group delay.
    pub latency_frames: usize,
}

/// Dynamic parameter handles used by a convolution processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledConvolutionParameters {
    /// Wet gain handle.
    pub gain_db: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled convolution processor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledConvolutionProcessor {
    /// Prepared immutable impulse response.
    pub prepared_ir: Arc<PreparedConvolutionIr>,
    /// Definition-relative or absolute asset path.
    pub asset_path: String,
    /// Whether the Definition supplied a SHA-256 constraint.
    pub asset_sha256_specified: bool,
    /// Dynamic parameter bindings.
    pub parameters: CompiledConvolutionParameters,
    /// Fixed partition latency.
    pub latency_frames: usize,
}

impl CompiledConvolutionProcessor {
    /// Return the number of channels in the prepared impulse response.
    #[must_use]
    pub fn source_channels(&self) -> usize {
        self.prepared_ir.source_channels
    }

    /// Return the source frame count before partition padding.
    #[must_use]
    pub fn source_frames(&self) -> usize {
        self.prepared_ir.source_frames
    }

    /// Return the number of prepared response frames.
    #[must_use]
    pub fn prepared_frames(&self) -> usize {
        self.prepared_ir.prepared_frames
    }

    /// Return the number of prepared FFT partitions.
    #[must_use]
    pub fn partition_count(&self) -> usize {
        self.prepared_ir.partition_count()
    }
}
/// Dynamic parameter handles used by a gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledGateParameters {
    /// Threshold handle.
    pub threshold_db: ParameterHandle,
    /// Range handle.
    pub range_db: ParameterHandle,
}

/// Compiled gate processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledGateProcessor {
    /// Hysteresis in decibels.
    pub hysteresis_db: f32,
    /// Fixed detector attack coefficient.
    pub detector_attack_coeff: f32,
    /// Fixed detector release coefficient.
    pub detector_release_coeff: f32,
    /// Attack coefficient.
    pub attack_coeff: f32,
    /// Hold duration in frames.
    pub hold_frames: usize,
    /// Release coefficient.
    pub release_coeff: f32,
    /// Detector source.
    pub detector: CompiledDynamicsDetector,
    /// Carrier delay in frames that lets the detector open before the peak arrives.
    pub latency_frames: usize,
    /// External input delay required to match the carrier timeline.
    pub external_input_alignment_frames: usize,
    /// Dynamic parameter bindings.
    pub parameters: CompiledGateParameters,
}

/// Compiled signal source used by a dynamics detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledDynamicsDetector {
    /// Detect the processor carrier.
    SelfSignal,
    /// Detect aligned external audio.
    ExternalAudio,
}

/// Dynamic parameters used by a vocoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledVocoderParameters {
    /// Modulator gain handle.
    pub modulator_gain_db: ParameterHandle,
    /// Wet output gain handle.
    pub output_gain_db: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled fixed-band vocoder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledVocoderProcessor {
    /// Analyzer attack coefficient.
    pub attack_coeff: f32,
    /// Analyzer release coefficient.
    pub release_coeff: f32,
    /// Unvoiced sibilance path amount.
    pub unvoiced_mix: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledVocoderParameters,
    /// External input delay required to match the carrier timeline.
    pub external_input_alignment_frames: usize,
}

/// Dynamic parameters used by envelope transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledEnvelopeTransferParameters {
    /// External input gain handle.
    pub input_gain_db: ParameterHandle,
    /// Minimum gain handle.
    pub floor_db: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled amplitude-envelope transfer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledEnvelopeTransferProcessor {
    /// Detector attack coefficient.
    pub attack_coeff: f32,
    /// Detector release coefficient.
    pub release_coeff: f32,
    /// Detection law of the external input detector.
    pub detection_mode: CompiledEnvelopeDetectionMode,
    /// RMS averaging coefficient.
    pub rms_coeff: f32,
    /// Envelope curve exponent.
    pub curve: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledEnvelopeTransferParameters,
    /// External input delay required to match the carrier timeline.
    pub external_input_alignment_frames: usize,
}

/// Dynamic parameters used by spectral morph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledSpectralMorphParameters {
    /// Magnitude morph handle.
    pub morph: ParameterHandle,
    /// Output gain handle.
    pub output_gain_db: ParameterHandle,
}

/// Compiled streaming spectral magnitude morph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledSpectralMorphProcessor {
    /// Dynamic parameter bindings.
    pub parameters: CompiledSpectralMorphParameters,
    /// External input delay required to match the carrier timeline.
    pub external_input_alignment_frames: usize,
}

/// Dynamic parameter handles used by a transient shaper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledTransientShaperParameters {
    /// Attack handle.
    pub attack: ParameterHandle,
    /// Sustain handle.
    pub sustain: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled transient shaper processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledTransientShaperProcessor {
    /// Fast detector attack coefficient.
    pub fast_attack_coeff: f32,
    /// Fast detector release coefficient.
    pub fast_release_coeff: f32,
    /// Slow detector attack coefficient.
    pub slow_attack_coeff: f32,
    /// Slow detector release coefficient.
    pub slow_release_coeff: f32,
    /// Output gain smoothing coefficient.
    pub gain_smooth_coeff: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledTransientShaperParameters,
}

/// Dynamic parameter handles used by a modulated delay effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledModulationDelayParameters {
    /// LFO rate handle.
    pub rate_hz: ParameterHandle,
    /// Delay depth handle.
    pub depth: ParameterHandle,
    /// Feedback handle.
    pub feedback: ParameterHandle,
    /// Stereo width handle.
    pub width: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled chorus processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledChorusProcessor {
    /// Center delay in frames.
    pub delay_frames: f32,
    /// Allocated maximum delay length in frames.
    pub max_delay_frames: usize,
    /// Process sample rate.
    pub sample_rate: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledModulationDelayParameters,
}

/// Compiled flanger processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledFlangerProcessor {
    /// Center delay in frames.
    pub delay_frames: f32,
    /// Allocated maximum delay length in frames.
    pub max_delay_frames: usize,
    /// Process sample rate.
    pub sample_rate: f32,
    /// Whether the wet path crosses zero relative delay.
    pub through_zero: bool,
    /// Dry-path delay in frames when through-zero is enabled.
    pub dry_delay_frames: usize,
    /// Fixed latency in frames.
    pub latency_frames: usize,
    /// Dynamic parameter bindings.
    pub parameters: CompiledModulationDelayParameters,
}

/// Dynamic parameter handles used by a phaser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledPhaserParameters {
    /// LFO rate handle.
    pub rate_hz: ParameterHandle,
    /// Sweep depth handle.
    pub depth: ParameterHandle,
    /// Feedback handle.
    pub feedback: ParameterHandle,
    /// Stereo width handle.
    pub width: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled phaser processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledPhaserProcessor {
    /// Number of all-pass stages.
    pub stages: u8,
    /// Sweep center frequency.
    pub center_hz: f32,
    /// Sweep range in octaves.
    pub sweep_octaves: f32,
    /// Process sample rate.
    pub sample_rate: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledPhaserParameters,
}

/// Dynamic parameter handles used by a compressor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledCompressorParameters {
    /// Threshold handle.
    pub threshold_db: ParameterHandle,
    /// Ratio handle.
    pub ratio: ParameterHandle,
    /// Makeup gain handle.
    pub makeup_gain_db: ParameterHandle,
    /// Dry/wet mix handle.
    pub mix: ParameterHandle,
}

/// Compiled compressor processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledCompressorProcessor {
    /// Attack coefficient.
    pub attack_coeff: f32,
    /// Release coefficient.
    pub release_coeff: f32,
    /// Fast release coefficient of the program-dependent release.
    pub release_fast_coeff: f32,
    /// Slow release coefficient of the program-dependent release.
    pub release_slow_coeff: f32,
    /// Program-level averaging coefficient.
    pub program_coeff: f32,
    /// Whether the release follows the program level.
    pub auto_release: bool,
    /// Soft-knee width.
    pub knee_db: f32,
    /// Detection law of the sidechain detector.
    pub detection_mode: CompiledCompressorDetectionMode,
    /// RMS averaging coefficient.
    pub rms_coeff: f32,
    /// Sidechain high-pass filter, or `None` for a flat sidechain.
    pub sidechain_hpf: Option<CompiledTptHpf>,
    /// Detector link ratio between the channels.
    pub stereo_link: f32,
    /// Detector source.
    pub detector: CompiledDynamicsDetector,
    /// External input delay required to match the carrier timeline.
    pub external_input_alignment_frames: usize,
    /// Dynamic parameter bindings.
    pub parameters: CompiledCompressorParameters,
}

/// Dynamic parameter handles used by a limiter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledLimiterParameters {
    /// Ceiling handle.
    pub ceiling_db: ParameterHandle,
    /// Input gain handle.
    pub input_gain_db: ParameterHandle,
}

/// Compiled limiter processor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledLimiterProcessor {
    /// Lookahead length in frames.
    pub lookahead_frames: usize,
    /// Whether the detector interpolates inter-sample peaks.
    pub true_peak: bool,
    /// Total algorithmic latency in frames.
    pub latency_frames: usize,
    /// Peak hold duration in frames.
    pub hold_frames: usize,
    /// Fast release coefficient of the program-dependent release.
    pub release_fast_coeff: f32,
    /// Slow release coefficient of the program-dependent release.
    pub release_slow_coeff: f32,
    /// Program-level averaging coefficient.
    pub program_coeff: f32,
    /// Dynamic parameter bindings.
    pub parameters: CompiledLimiterParameters,
}

/// Detection law used by a compiled compressor sidechain detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledCompressorDetectionMode {
    /// Instantaneous stereo peak detection.
    Peak,
    /// Exponentially smoothed RMS detection.
    Rms,
    /// Equal blend of instantaneous peak and RMS detection.
    PeakRms,
}

/// Detection law used by a compiled envelope-transfer detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledEnvelopeDetectionMode {
    /// Instantaneous stereo peak detection.
    Peak,
    /// Exponentially smoothed RMS detection.
    Rms,
}

/// Second-order Butterworth high-pass used by a sidechain path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledTptHpf {
    coefficients: SvfCoefficients,
}

impl CompiledTptHpf {
    /// Construct the sidechain high-pass from its cutoff and sample rate.
    #[must_use]
    pub fn butterworth(cutoff_hz: f32, sample_rate: f64) -> Self {
        Self {
            coefficients: SvfCoefficients::compute(
                sample_rate,
                SvfMode::HighPass,
                cutoff_hz,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
            ),
        }
    }

    /// Return the filter coefficients.
    #[must_use]
    pub(crate) fn coefficients(&self) -> &SvfCoefficients {
        &self.coefficients
    }
}

/// A compiled delay time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompiledDelayTime {
    /// Time in seconds.
    Seconds(f64),
    /// Time in quarter-note beats.
    Beats(f64),
}

/// A compiled feed-forward delay tap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledDelayTap {
    /// Tap time.
    pub time: CompiledDelayTime,
    /// Linear tap gain.
    pub gain_linear: f32,
}

/// Compiled delay processor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledDelayProcessor {
    /// Primary delay time.
    pub time: CompiledDelayTime,
    /// Feedback routing mode.
    pub feedback_mode: DelayFeedbackMode,
    /// Feed-forward taps.
    pub taps: Box<[CompiledDelayTap]>,
    /// Maximum allocated delay length in frames.
    pub max_delay_frames: usize,
    /// Wet tap normalization.
    pub wet_normalization: f32,
    /// Feedback low-pass coefficient.
    pub low_pass_coeff: f32,
    /// Feedback high-pass coefficient.
    pub high_pass_coeff: f32,
    /// Feedback saturation amount.
    pub drive: f32,
    /// Wow and flutter modulation amount.
    pub modulation: f32,
    /// Feedback handle.
    pub feedback: ParameterHandle,
    /// Mix handle.
    pub mix: ParameterHandle,
}

/// Delay-line source used by one Dattorro stereo output tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReverbTapSource {
    /// The first long delay in the left tank.
    LeftLongDelay,
    /// The second all-pass delay in the left tank.
    LeftTankAllpass,
    /// The final output delay in the left tank.
    LeftOutputDelay,
    /// The first long delay in the right tank.
    RightLongDelay,
    /// The second all-pass delay in the right tank.
    RightTankAllpass,
    /// The final output delay in the right tank.
    RightOutputDelay,
}

/// One sample-rate-scaled Dattorro output tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReverbOutputTap {
    /// Delay-line containing the tap source.
    pub source: ReverbTapSource,
    /// Offset into that delay-line.
    pub delay_frames: usize,
    /// Signed contribution to the output accumulator.
    pub sign: i8,
}

/// One early-reflection tap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbEarlyTap {
    /// Delay length in frames.
    pub delay_frames: usize,
    /// Signed tap gain.
    pub gain: f32,
    /// Whether the tap reads the opposite input channel.
    pub cross_channel: bool,
}

/// Feedback network used by the reverb.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum CompiledReverbTopology {
    /// Stereo Dattorro plate.
    Plate {
        /// Left input diffusion delay lengths.
        input_diffusion_left: [usize; 4],
        /// Right input diffusion delay lengths.
        input_diffusion_right: [usize; 4],
        /// Left tank delay lengths.
        tank_left_lengths: [usize; 4],
        /// Right tank delay lengths.
        tank_right_lengths: [usize; 4],
        /// Left stereo output taps.
        left_output_taps: [ReverbOutputTap; 7],
        /// Right stereo output taps.
        right_output_taps: [ReverbOutputTap; 7],
        /// Per-sample modulation phase increments.
        lfo_increments: [f32; 4],
        /// Primary tank all-pass excursion in frames.
        primary_excursion: f32,
        /// Secondary tank all-pass excursion in frames.
        secondary_excursion: f32,
    },
    /// Eight-channel Hadamard feedback delay network.
    Hall {
        /// Left input diffusion delay lengths.
        input_diffusion_left: [usize; 4],
        /// Right input diffusion delay lengths.
        input_diffusion_right: [usize; 4],
        /// Feedback delay lengths.
        delay_lengths: [usize; 8],
        /// Per-sample modulation phase increments.
        lfo_increments: [f32; 8],
        /// Modulation excursion in frames.
        modulation_excursion: f32,
        /// Reference delay used by the decay gain.
        reference_delay_frames: f32,
    },
}

/// Compiled stereo reverb processor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledReverbProcessor {
    /// Process sample rate.
    pub sample_rate: f32,
    /// Static pre-delay in frames.
    pub pre_delay_frames: usize,
    /// One-pole input bandwidth coefficient.
    pub input_bandwidth_coeff: f32,
    /// One-pole wet low-cut coefficient.
    pub low_cut_coeff: f32,
    /// Early-reflection blend amount.
    pub early_reflections_mix: f32,
    /// Left early-reflection taps.
    pub er_left_taps: [ReverbEarlyTap; 6],
    /// Right early-reflection taps.
    pub er_right_taps: [ReverbEarlyTap; 6],
    /// Early-reflection normalization gain.
    pub er_normalization: f32,
    /// Decay handle.
    pub decay: ParameterHandle,
    /// Damping handle.
    pub damping: ParameterHandle,
    /// Width handle.
    pub width: ParameterHandle,
    /// Mix handle.
    pub mix: ParameterHandle,
    /// Selected reverberation network.
    pub topology: CompiledReverbTopology,
}

/// Processor kind with all control bindings resolved.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum CompiledProcessorKind {
    /// State-variable filter processor.
    Filter(CompiledFilterProcessor),
    /// Four-pole ladder filter processor.
    LadderFilter(CompiledLadderFilterProcessor),
    /// Soft-clipping drive processor.
    Drive(CompiledDriveProcessor),
    /// Three-band equalizer processor.
    Eq(CompiledEqProcessor),
    /// Five-band formant processor.
    Formant(CompiledFormantProcessor),
    /// Tuned resonator processor.
    Resonator(CompiledResonatorProcessor),
    /// Bitcrusher processor.
    Bitcrusher(CompiledBitcrusherProcessor),
    /// Chorus processor.
    Chorus(CompiledChorusProcessor),
    /// Flanger processor.
    Flanger(CompiledFlangerProcessor),
    /// Phaser processor.
    Phaser(CompiledPhaserProcessor),
    /// Frequency shifter processor.
    FrequencyShifter(CompiledFrequencyShifterProcessor),
    /// Stereo delay processor.
    Delay(CompiledDelayProcessor),
    /// Stereo plate reverb processor.
    Reverb(CompiledReverbProcessor),
    /// Impulse-response convolution processor.
    Convolution(CompiledConvolutionProcessor),
    /// Stereo-linked gate processor.
    Gate(CompiledGateProcessor),
    /// Fixed-band external-audio vocoder.
    Vocoder(CompiledVocoderProcessor),
    /// External amplitude-envelope transfer.
    EnvelopeTransfer(CompiledEnvelopeTransferProcessor),
    /// Streaming external spectral morph.
    SpectralMorph(CompiledSpectralMorphProcessor),
    /// Transient shaper processor.
    TransientShaper(CompiledTransientShaperProcessor),
    /// Stereo-linked compressor processor.
    Compressor(CompiledCompressorProcessor),
    /// Zero-latency limiter processor.
    Limiter(CompiledLimiterProcessor),
}

impl CompiledProcessorKind {
    /// Return fixed algorithmic latency introduced by this processor.
    #[must_use]
    pub fn intrinsic_latency_frames(&self) -> usize {
        match self {
            Self::FrequencyShifter(value) => value.latency_frames,
            Self::Flanger(value) => value.latency_frames,
            Self::Convolution(value) => value.latency_frames,
            Self::SpectralMorph(_) => SPECTRAL_MORPH_LATENCY_FRAMES,
            Self::Limiter(value) => value.latency_frames,
            Self::Gate(value) => value.latency_frames,
            Self::Filter(_)
            | Self::LadderFilter(_)
            | Self::Drive(_)
            | Self::Eq(_)
            | Self::Formant(_)
            | Self::Resonator(_)
            | Self::Bitcrusher(_)
            | Self::Chorus(_)
            | Self::Phaser(_)
            | Self::Delay(_)
            | Self::Reverb(_)
            | Self::Vocoder(_)
            | Self::EnvelopeTransfer(_)
            | Self::TransientShaper(_)
            | Self::Compressor(_) => 0,
        }
    }
}

/// One processor in a Definition-ordered chain.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledProcessor {
    /// Stable processor identifier.
    pub id: String,
    /// Compiled processor kind.
    pub processor: CompiledProcessorKind,
}
