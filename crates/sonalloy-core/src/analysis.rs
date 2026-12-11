use ebur128::{EbuR128, Mode as EbuMode};
use realfft::RealFftPlanner;
use rustfft::num_complex::Complex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::render::RenderedAudio;

const ACTIVITY_THRESHOLD_DBFS: f32 = -80.0;
const MAX_REPORTED_PEAKS: usize = 8;
const DEFAULT_MAX_FFT_SIZE: usize = 16_384;
const MIN_CONFIGURED_FFT_SIZE: usize = 64;
const MAX_CONFIGURED_FFT_SIZE: usize = 65_536;
const DISCONTINUITY_RATIO_THRESHOLD: f32 = 8.0;
const DISCONTINUITY_MIN_ABS_THIRD_DIFF: f32 = 1.0e-3;
const DISCONTINUITY_BACKGROUND_FLOOR: f32 = 1.0e-4;
const DISCONTINUITY_GUARD_FRAMES: usize = 4;
const DISCONTINUITY_WINDOW_FRAMES: usize = 64;
const DISCONTINUITY_MERGE_GAP_FRAMES: usize = 4;
const MAX_REPORTED_DISCONTINUITIES: usize = 16;
const STEREO_LOW_BAND_MIN_HZ: f32 = 20.0;
const STEREO_LOW_BAND_MAX_HZ: f32 = 120.0;
const MONO_COMPATIBILITY_FLOOR_RATIO: f64 = 1.0e-12;
const SFM_POWER_FLOOR: f64 = 1.0e-20;
const RELEASE_THRESHOLD_RATIO: f64 = 0.25;
const SEGMENT_RMS_WINDOW_SECONDS: f64 = 0.010;

/// Options controlling deterministic render analysis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioAnalysisOptions {
    /// Optional known frequency used for harmonic, aliasing, SFDR, and distortion measurements.
    pub reference_frequency_hz: Option<f32>,
    /// Optional upper bound for the FFT size. Must be a power of two in 64..=65536.
    /// Defaults to 16384 when omitted.
    pub max_fft_size: Option<usize>,
}

/// Error returned when rendered audio cannot be analyzed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AudioAnalysisError {
    /// The rendered sample rate is zero.
    #[error("audio sample rate must be greater than zero")]
    InvalidSampleRate,
    /// The rendered audio has no channel data.
    #[error("audio must contain at least one channel")]
    NoChannels,
    /// Channels do not contain the same number of frames.
    #[error("audio channels must contain the same number of frames")]
    UnequalChannelLengths,
    /// The harmonic reference is not a positive finite frequency.
    #[error("reference frequency must be finite and greater than zero")]
    InvalidReferenceFrequency,
    /// The requested maximum FFT size is not a supported power of two.
    #[error("max fft size must be a power of two between 64 and 65536")]
    InvalidFftSize,
}

/// Deterministic facts measured from one rendered audio buffer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioAnalysis {
    /// Output sample rate.
    pub sample_rate: u32,
    /// Number of output channels.
    pub channels: usize,
    /// Number of rendered frames.
    pub frames: usize,
    /// Duration in seconds.
    pub duration_seconds: f64,
    /// Whether every input sample was finite.
    pub finite: bool,
    /// Aggregate level, true peak, and loudness metrics.
    pub level: LevelAnalysis,
    /// Arithmetic mean for each channel.
    pub dc: Vec<f32>,
    /// Threshold-based activity locations.
    pub activity: ActivityAnalysis,
    /// Third-order difference discontinuity and click metrics.
    pub continuity: ContinuityAnalysis,
    /// Broadband, band-split stereo correlation, and mono compatibility metrics.
    pub stereo: StereoAnalysis,
    /// Deterministic spectrum and reference-frequency distortion summary.
    pub spectrum: SpectrumAnalysis,
    /// Attack, sustain, and release temporal profile, or null for silence.
    pub segments: Option<TemporalSegmentAnalysis>,
}

/// Aggregate level, true peak, and ITU-R BS.1770 loudness facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelAnalysis {
    /// Maximum absolute sample over all channels.
    pub peak: f32,
    /// Peak in dBFS, or null for digital silence.
    pub peak_dbfs: Option<f32>,
    /// Root mean square over all finite samples.
    pub rms: f32,
    /// RMS in dBFS, or null for digital silence.
    pub rms_dbfs: Option<f32>,
    /// Peak-to-RMS ratio in dB, or null when either value is zero.
    pub crest_factor_db: Option<f32>,
    /// Whether the floating-point sample peak exceeds full scale.
    pub over_full_scale: bool,
    /// Maximum 4x oversampled true peak amplitude across channels.
    pub true_peak: f32,
    /// Maximum 4x oversampled true peak in dBTP, or null for digital silence.
    pub true_peak_dbtp: Option<f32>,
    /// ITU-R BS.1770 integrated loudness in LUFS, or null when silent or shorter than one gating block.
    pub integrated_lufs: Option<f32>,
}

/// Threshold-based signal activity facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityAnalysis {
    /// Fixed activity threshold in dBFS.
    pub threshold_dbfs: f32,
    /// First active frame, or null for silence.
    pub first_frame: Option<usize>,
    /// Overall peak frame, or null for silence.
    pub peak_frame: Option<usize>,
    /// Last active frame, or null for silence.
    pub last_frame: Option<usize>,
}

/// Higher-order continuity and click detection facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuityAnalysis {
    /// Threshold applied to the ratio of third-order difference to local background RMS.
    pub ratio_threshold: f32,
    /// Greatest adjacent-frame absolute delta across channels.
    pub max_adjacent_frame_delta: f32,
    /// Greatest third-order difference magnitude across channels.
    pub max_third_order_delta: f32,
    /// Greatest third-order difference ratio to local background RMS across channels.
    pub max_discontinuity_ratio: f32,
    /// Number of merged discontinuity/click events above threshold.
    pub discontinuity_count: usize,
    /// First up to sixteen detected discontinuity start frame indices.
    pub first_discontinuity_frames: Vec<usize>,
}

/// Stereo relationship and mono fold-down facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StereoAnalysis {
    /// Broadband Pearson zero-mean correlation, or null when undefined.
    pub correlation: Option<f32>,
    /// Low-band (20-120 Hz) cross-spectral correlation, or null when undefined.
    pub low_band_correlation: Option<f32>,
    /// Mid/high-band (120 Hz - Nyquist) cross-spectral correlation, or null when undefined.
    pub mid_high_band_correlation: Option<f32>,
    /// Mono fold-down power loss in dB (<= 0.0; -120.0 on full cancellation), or null when undefined.
    pub mono_compatibility_loss_db: Option<f32>,
}

/// Spectrum, timbral shape, and reference-frequency distortion facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectrumAnalysis {
    /// Non-overlapping frequency-band powers from the channel-averaged Hann power spectrum.
    pub bands: Vec<SpectralBand>,
    /// FFT size used for the summary, or zero when no FFT can be formed.
    pub fft_size: usize,
    /// Hop size used between windows, or zero when no FFT can be formed.
    pub hop_size: usize,
    /// Power-weighted spectral centroid in Hz.
    pub spectral_centroid_hz: Option<f32>,
    /// Spectral flatness measure (geometric/arithmetic mean ratio in 0..=1).
    pub spectral_flatness: Option<f32>,
    /// Frequency below which 85% of positive-frequency power resides.
    pub spectral_rolloff_85_hz: Option<f32>,
    /// Frequency below which 95% of positive-frequency power resides.
    pub spectral_rolloff_95_hz: Option<f32>,
    /// Mean normalized L2 spectral flux across consecutive STFT windows, or null when windows < 2.
    pub spectral_flux_mean: Option<f32>,
    /// Maximum normalized L2 spectral flux across consecutive STFT windows, or null when windows < 2.
    pub spectral_flux_max: Option<f32>,
    /// Strongest local spectral peaks.
    pub peaks: Vec<SpectralPeak>,
    /// Known fundamental frequency supplied by options.
    pub reference_frequency_hz: Option<f32>,
    /// Fraction of Blackman-Harris power within integer harmonic guard bands.
    pub harmonic_energy_ratio: Option<f32>,
    /// Fraction of Blackman-Harris power outside integer harmonic guard bands (aliasing + noise).
    pub aliasing_energy_ratio: Option<f32>,
    /// Strongest non-harmonic peak relative to the fundamental peak in dBc (negative SFDR).
    pub max_spurious_peak_dbc: Option<f32>,
    /// Total harmonic distortion amplitude ratio `sqrt(P_harm2 / P_1)`.
    pub thd_ratio: Option<f32>,
    /// Total harmonic distortion in dB: `10 log10(P_harm2 / P_1)`.
    pub thd_db: Option<f32>,
    /// Total harmonic distortion plus noise amplitude ratio `sqrt((P_total - P_1) / P_1)`.
    pub thd_n_ratio: Option<f32>,
    /// Total harmonic distortion plus noise in dB: `10 log10((P_total - P_1) / P_1)`.
    pub thd_n_db: Option<f32>,
}

/// Energy in a frequency band of the Hann-windowed channel-averaged power spectrum.
/// Bands are half-open; the last available band includes the Nyquist bin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectralBand {
    /// Inclusive lower frequency boundary in Hz.
    pub lower_hz: f32,
    /// Upper frequency boundary in Hz, clipped to Nyquist; empty bands have equal boundaries.
    pub upper_hz: f32,
    /// Window-power-corrected mean-square energy, or null if no bins are available.
    pub mean_square: Option<f32>,
    /// Band power in dBFS (10 log10 mean square), or null for zero/unavailable power.
    pub power_dbfs: Option<f32>,
    /// Fraction of all positive-frequency power, or null for silence/unavailable bins.
    pub energy_ratio: Option<f32>,
}

/// One local maximum in the averaged spectrum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectralPeak {
    /// Center frequency of the FFT bin.
    pub frequency_hz: f32,
    /// Power relative to the strongest reported peak.
    pub relative_power: f32,
}

/// Attack, sustain, and release temporal summary over the active signal range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemporalSegmentAnalysis {
    /// Attack segment from first active frame through peak frame.
    pub attack: SegmentMetrics,
    /// Sustain segment between attack end and release onset, or null when absent.
    pub sustain: Option<SegmentMetrics>,
    /// Release segment from -12 dB decay onset through last active frame, or null when absent.
    pub release: Option<SegmentMetrics>,
}

/// Acoustic summary of one half-open frame range `[start_frame, end_frame)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentMetrics {
    /// Inclusive start frame index.
    pub start_frame: usize,
    /// Exclusive end frame index.
    pub end_frame: usize,
    /// Segment duration in seconds.
    pub duration_seconds: f64,
    /// Peak level in dBFS, or null for silence.
    pub peak_dbfs: Option<f32>,
    /// RMS level in dBFS, or null for silence.
    pub rms_dbfs: Option<f32>,
    /// Power-weighted spectral centroid in Hz, or null when FFT cannot be formed.
    pub spectral_centroid_hz: Option<f32>,
}

/// Analyze a rendered buffer without reading or writing a file.
///
/// # Errors
///
/// Returns an error when the buffer shape, FFT size, or requested harmonic reference is invalid.
#[allow(clippy::too_many_lines)]
pub fn analyze_rendered_audio(
    audio: &RenderedAudio,
    options: AudioAnalysisOptions,
) -> Result<AudioAnalysis, AudioAnalysisError> {
    if audio.sample_rate == 0 {
        return Err(AudioAnalysisError::InvalidSampleRate);
    }
    if audio.channels.is_empty() {
        return Err(AudioAnalysisError::NoChannels);
    }
    let frames = audio.channels[0].len();
    if audio.channels.iter().any(|channel| channel.len() != frames) {
        return Err(AudioAnalysisError::UnequalChannelLengths);
    }
    if let Some(reference) = options.reference_frequency_hz {
        if !reference.is_finite() || reference <= 0.0 {
            return Err(AudioAnalysisError::InvalidReferenceFrequency);
        }
    }
    let fft_cap = options.max_fft_size.unwrap_or(DEFAULT_MAX_FFT_SIZE);
    if !(MIN_CONFIGURED_FFT_SIZE..=MAX_CONFIGURED_FFT_SIZE).contains(&fft_cap)
        || !fft_cap.is_power_of_two()
    {
        return Err(AudioAnalysisError::InvalidFftSize);
    }

    let activity_threshold = 10.0_f32.powf(ACTIVITY_THRESHOLD_DBFS / 20.0);
    let mut finite = true;
    let mut peak = 0.0_f32;
    let mut sum_squares = 0.0_f64;
    let mut sample_count = 0_usize;
    let mut peak_frame = None;
    let mut peak_frame_value = 0.0_f32;
    let mut first_activity = None;
    let mut last_activity = None;
    let mut channel_sums = vec![0.0_f64; audio.channels.len()];
    let mut channel_counts = vec![0_usize; audio.channels.len()];
    for frame in 0..frames {
        let mut frame_peak = 0.0_f32;
        for (index, channel) in audio.channels.iter().enumerate() {
            let sample = channel[frame];
            if !sample.is_finite() {
                finite = false;
                continue;
            }
            let magnitude = sample.abs();
            frame_peak = frame_peak.max(magnitude);
            peak = peak.max(magnitude);
            sum_squares += f64::from(sample) * f64::from(sample);
            sample_count += 1;
            channel_sums[index] += f64::from(sample);
            channel_counts[index] += 1;
        }
        if frame_peak > peak_frame_value {
            peak_frame_value = frame_peak;
            peak_frame = Some(frame);
        }
        if frame_peak >= activity_threshold {
            first_activity.get_or_insert(frame);
            last_activity = Some(frame);
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let rms = if sample_count == 0 {
        0.0
    } else {
        (sum_squares / sample_count as f64).sqrt() as f32
    };
    let peak_dbfs = dbfs(peak);
    let rms_dbfs = dbfs(rms);
    let crest_factor_db = match (peak_dbfs, rms_dbfs) {
        (Some(peak), Some(rms)) => Some(peak - rms),
        _ => None,
    };
    let dc = audio
        .channels
        .iter()
        .enumerate()
        .map(|(index, channel)| {
            let count = channel_counts[index];
            if count == 0 || channel.is_empty() {
                0.0
            } else {
                #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
                {
                    (channel_sums[index] / count as f64) as f32
                }
            }
        })
        .collect();
    let (true_peak, true_peak_dbtp, integrated_lufs) = loudness(audio, finite, peak, peak_dbfs);
    let activity = ActivityAnalysis {
        threshold_dbfs: ACTIVITY_THRESHOLD_DBFS,
        first_frame: first_activity,
        peak_frame,
        last_frame: last_activity,
    };
    let hann = largest_power_of_two(frames)
        .filter(|size| *size >= 2)
        .map(|size| size.min(fft_cap))
        .map_or_else(StftAnalysis::empty, |fft_size| {
            let channels = audio.channels.iter().map(Vec::as_slice).collect::<Vec<_>>();
            stft_analysis(
                &channels,
                fft_size,
                fft_size / 2,
                WindowKind::Hann,
                true,
                true,
            )
        });
    let continuity = continuity(audio);
    let stereo = stereo_analysis(audio, &hann);
    let spectrum = spectrum(audio, &hann, options.reference_frequency_hz);
    let segments = temporal_segments(audio, &activity, fft_cap);

    Ok(AudioAnalysis {
        sample_rate: audio.sample_rate,
        channels: audio.channels.len(),
        frames,
        duration_seconds: duration_seconds(frames, audio.sample_rate),
        finite,
        level: LevelAnalysis {
            peak,
            peak_dbfs,
            rms,
            rms_dbfs,
            crest_factor_db,
            over_full_scale: peak > 1.0,
            true_peak,
            true_peak_dbtp,
            integrated_lufs,
        },
        dc,
        activity,
        continuity,
        stereo,
        spectrum,
        segments,
    })
}

fn dbfs(value: f32) -> Option<f32> {
    (value > 0.0 && value.is_finite()).then(|| 20.0 * value.log10())
}

#[allow(clippy::cast_precision_loss)]
fn duration_seconds(frames: usize, sample_rate: u32) -> f64 {
    frames as f64 / f64::from(sample_rate)
}

fn trim(value: Option<f32>) -> Option<f32> {
    value.map(|value| value.clamp(-1.0, 1.0))
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn loudness(
    audio: &RenderedAudio,
    finite: bool,
    peak: f32,
    peak_dbfs: Option<f32>,
) -> (f32, Option<f32>, Option<f32>) {
    if peak <= 0.0 {
        return (0.0, None, None);
    }
    let Ok(channel_count) = u32::try_from(audio.channels.len()) else {
        return (peak, peak_dbfs, None);
    };
    let Ok(mut meter) = EbuR128::new(
        channel_count,
        audio.sample_rate,
        EbuMode::I | EbuMode::TRUE_PEAK,
    ) else {
        return (peak, peak_dbfs, None);
    };
    let sanitized;
    let channels = if finite {
        audio.channels.iter().map(Vec::as_slice).collect::<Vec<_>>()
    } else {
        sanitized = audio
            .channels
            .iter()
            .map(|channel| {
                channel
                    .iter()
                    .map(|sample| if sample.is_finite() { *sample } else { 0.0 })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        sanitized.iter().map(Vec::as_slice).collect::<Vec<_>>()
    };
    if meter.add_frames_planar_f32(&channels).is_err() {
        return (peak, peak_dbfs, None);
    }
    let mut true_peak = 0.0_f64;
    for channel in 0..channel_count {
        let Ok(channel_peak) = meter.true_peak(channel) else {
            return (peak, peak_dbfs, None);
        };
        true_peak = true_peak.max(channel_peak);
    }
    let integrated_lufs = meter
        .loudness_global()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| value as f32);
    #[allow(clippy::cast_possible_truncation)]
    let true_peak = true_peak as f32;
    (true_peak, dbfs(true_peak), integrated_lufs)
}

fn largest_power_of_two(frames: usize) -> Option<usize> {
    (frames > 0)
        .then(|| usize::BITS as usize - frames.leading_zeros() as usize - 1)
        .map(|power| 1_usize << power)
}

#[allow(clippy::cast_possible_truncation)]
fn continuity(audio: &RenderedAudio) -> ContinuityAnalysis {
    let frames = audio.frames();
    let mut max_adjacent = 0.0_f32;
    for frame in 1..frames {
        for channel in &audio.channels {
            let delta = (channel[frame] - channel[frame - 1]).abs();
            if delta.is_finite() {
                max_adjacent = max_adjacent.max(delta);
            }
        }
    }
    let mut max_third = 0.0_f32;
    let mut max_ratio = 0.0_f32;
    let mut candidates = Vec::new();
    if frames >= 4 {
        for channel in &audio.channels {
            let mut third = vec![0.0_f32; frames];
            let mut valid = vec![false; frames];
            for frame in 3..frames {
                let (a, b, c, d) = (
                    channel[frame - 3],
                    channel[frame - 2],
                    channel[frame - 1],
                    channel[frame],
                );
                if !(a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite()) {
                    continue;
                }
                let value = d - 3.0 * c + 3.0 * b - a;
                let magnitude = value.abs();
                if magnitude.is_finite() {
                    third[frame] = value;
                    valid[frame] = true;
                    max_third = max_third.max(magnitude);
                }
            }
            let mut prefix_square = vec![0.0_f64; frames + 1];
            let mut prefix_count = vec![0_usize; frames + 1];
            for frame in 0..frames {
                prefix_square[frame + 1] =
                    prefix_square[frame] + f64::from(third[frame]) * f64::from(third[frame]);
                prefix_count[frame + 1] = prefix_count[frame] + usize::from(valid[frame]);
            }
            for frame in 3..frames {
                if !valid[frame] {
                    continue;
                }
                let left_start = 3.max(
                    frame.saturating_sub(DISCONTINUITY_GUARD_FRAMES + DISCONTINUITY_WINDOW_FRAMES),
                );
                let left_end = 3.max(frame.saturating_sub(DISCONTINUITY_GUARD_FRAMES));
                let right_start = frames.min(frame + DISCONTINUITY_GUARD_FRAMES + 1);
                let right_end = frames
                    .min(frame + DISCONTINUITY_GUARD_FRAMES + 1 + DISCONTINUITY_WINDOW_FRAMES);
                let background_square = prefix_square[left_end] - prefix_square[left_start]
                    + prefix_square[right_end]
                    - prefix_square[right_start];
                let background_count = prefix_count[left_end] - prefix_count[left_start]
                    + prefix_count[right_end]
                    - prefix_count[right_start];
                let background_rms = if background_count == 0 {
                    0.0
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    (background_square / background_count as f64).sqrt()
                };
                let magnitude = third[frame].abs();
                let ratio = f64::from(magnitude)
                    / background_rms.max(f64::from(DISCONTINUITY_BACKGROUND_FLOOR));
                if magnitude >= DISCONTINUITY_MIN_ABS_THIRD_DIFF {
                    max_ratio = max_ratio.max(ratio as f32);
                    if ratio > f64::from(DISCONTINUITY_RATIO_THRESHOLD) {
                        candidates.push(frame);
                    }
                }
            }
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    let mut discontinuity_count = 0;
    let mut first_discontinuity_frames = Vec::new();
    let mut previous = None;
    for frame in candidates {
        if previous.is_none_or(|value| frame - value > DISCONTINUITY_MERGE_GAP_FRAMES) {
            discontinuity_count += 1;
            if first_discontinuity_frames.len() < MAX_REPORTED_DISCONTINUITIES {
                first_discontinuity_frames.push(frame);
            }
        }
        previous = Some(frame);
    }
    ContinuityAnalysis {
        ratio_threshold: DISCONTINUITY_RATIO_THRESHOLD,
        max_adjacent_frame_delta: max_adjacent,
        max_third_order_delta: max_third,
        max_discontinuity_ratio: max_ratio,
        discontinuity_count,
        first_discontinuity_frames,
    }
}

fn stereo_correlation(audio: &RenderedAudio) -> Option<f32> {
    let (left, right) = audio.channels.first().zip(audio.channels.get(1))?;
    let mut count = 0_usize;
    let mut left_sum = 0.0_f64;
    let mut right_sum = 0.0_f64;
    for (&left_sample, &right_sample) in left.iter().zip(right) {
        if left_sample.is_finite() && right_sample.is_finite() {
            left_sum += f64::from(left_sample);
            right_sum += f64::from(right_sample);
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let (left_mean, right_mean) = (left_sum / count as f64, right_sum / count as f64);
    let (mut numerator, mut left_energy, mut right_energy) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (&left_sample, &right_sample) in left.iter().zip(right) {
        if !left_sample.is_finite() || !right_sample.is_finite() {
            continue;
        }
        let left_delta = f64::from(left_sample) - left_mean;
        let right_delta = f64::from(right_sample) - right_mean;
        numerator += left_delta * right_delta;
        left_energy += left_delta * left_delta;
        right_energy += right_delta * right_delta;
    }
    let denominator = (left_energy * right_energy).sqrt();
    #[allow(clippy::cast_possible_truncation)]
    (denominator > 0.0).then(|| (numerator / denominator) as f32)
}

fn mono_compatibility_loss_db(audio: &RenderedAudio) -> Option<f32> {
    let (left, right) = audio.channels.first().zip(audio.channels.get(1))?;
    let mut count = 0_usize;
    let mut stereo_power = 0.0_f64;
    let mut mono_power = 0.0_f64;
    for (&left_sample, &right_sample) in left.iter().zip(right) {
        if !left_sample.is_finite() || !right_sample.is_finite() {
            continue;
        }
        let left_sample = f64::from(left_sample);
        let right_sample = f64::from(right_sample);
        stereo_power += left_sample * left_sample + right_sample * right_sample;
        let mid = f64::midpoint(left_sample, right_sample);
        mono_power += mid * mid;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let (stereo_power, mono_power) = (
        stereo_power / (2.0 * count as f64),
        mono_power / count as f64,
    );
    if stereo_power <= 0.0 {
        return None;
    }
    let ratio = (mono_power / stereo_power).max(MONO_COMPATIBILITY_FLOOR_RATIO);
    #[allow(clippy::cast_possible_truncation)]
    Some((10.0 * ratio.log10()).min(0.0) as f32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowKind {
    Hann,
    BlackmanHarris,
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn window_coefficients(kind: WindowKind, size: usize) -> Vec<f32> {
    (0..size)
        .map(|index| {
            let angle = std::f64::consts::TAU * index as f64 / size as f64;
            match kind {
                WindowKind::Hann => (0.5 - 0.5 * angle.cos()) as f32,
                WindowKind::BlackmanHarris => {
                    (0.35875 - 0.48829 * angle.cos() + 0.14128 * (2.0 * angle).cos()
                        - 0.01168 * (3.0 * angle).cos()) as f32
                }
            }
        })
        .collect()
}

struct StftAnalysis {
    fft_size: usize,
    hop_size: usize,
    windows: usize,
    power: Vec<f32>,
    amplitudes: Vec<Vec<f32>>,
    cross_spectrum: Vec<f64>,
    left_energy: Vec<f64>,
    right_energy: Vec<f64>,
}

impl StftAnalysis {
    fn empty() -> Self {
        Self {
            fft_size: 0,
            hop_size: 0,
            windows: 0,
            power: Vec::new(),
            amplitudes: Vec::new(),
            cross_spectrum: Vec::new(),
            left_energy: Vec::new(),
            right_energy: Vec::new(),
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn stft_analysis(
    channels: &[&[f32]],
    fft_size: usize,
    hop_size: usize,
    kind: WindowKind,
    flux: bool,
    cross: bool,
) -> StftAnalysis {
    let frames = channels.first().map_or(0, |channel| channel.len());
    let window = window_coefficients(kind, fft_size);
    let mut planner = RealFftPlanner::<f32>::new();
    let plan = planner.plan_fft_forward(fft_size);
    let bins = fft_size / 2 + 1;
    let mut input = plan.make_input_vec();
    let mut outputs = vec![vec![Complex::new(0.0_f32, 0.0_f32); bins]; channels.len()];
    let mut power = vec![0.0_f32; bins];
    let mut amplitudes = Vec::new();
    let mut cross_spectrum = vec![0.0_f64; bins];
    let mut left_energy = vec![0.0_f64; bins];
    let mut right_energy = vec![0.0_f64; bins];
    let mut windows = 0_usize;
    let mut start = 0_usize;
    while start + fft_size <= frames {
        for (channel, output) in channels.iter().zip(&mut outputs) {
            for ((sample, window), value) in input
                .iter_mut()
                .zip(&window)
                .zip(&channel[start..start + fft_size])
            {
                *sample = if value.is_finite() {
                    value * window
                } else {
                    0.0
                };
            }
            plan.process(&mut input, output)
                .expect("FFT buffers match their plan");
        }
        let channel_scale = 1.0 / channels.len() as f32;
        let mut window_amplitudes = Vec::with_capacity(bins);
        for (bin, accumulator) in power.iter_mut().enumerate() {
            let mean_power = outputs
                .iter()
                .map(|output| output[bin].norm_sqr())
                .sum::<f32>()
                * channel_scale;
            *accumulator += mean_power;
            if flux {
                window_amplitudes.push(mean_power.sqrt());
            }
        }
        if flux {
            amplitudes.push(window_amplitudes);
        }
        if cross && channels.len() >= 2 {
            let left = &outputs[0];
            let right = &outputs[1];
            for bin in 0..bins {
                cross_spectrum[bin] += f64::from((left[bin] * right[bin].conj()).re);
                left_energy[bin] += f64::from(left[bin].norm_sqr());
                right_energy[bin] += f64::from(right[bin].norm_sqr());
            }
        }
        windows += 1;
        start += hop_size;
    }
    StftAnalysis {
        fft_size,
        hop_size,
        windows,
        power,
        amplitudes,
        cross_spectrum,
        left_energy,
        right_energy,
    }
}

#[allow(clippy::cast_precision_loss)]
fn spectral_bands(
    power: &[f32],
    sample_rate: u32,
    fft_size: usize,
    windows: usize,
) -> Vec<SpectralBand> {
    let nyquist = sample_rate as f32 / 2.0;
    let bin_hz = if fft_size == 0 {
        0.0
    } else {
        sample_rate as f32 / fft_size as f32
    };
    let total: f32 = power
        .iter()
        .enumerate()
        .skip(1)
        .map(|(bin, value)| value * one_sided_weight(bin, fft_size))
        .sum();
    [20.0_f32, 60.0, 120.0, 250.0, 500.0, 2000.0, 6000.0, 20000.0]
        .windows(2)
        .map(|bounds| {
            let lower = bounds[0];
            let upper = bounds[1].min(nyquist);
            let mut bins = 0;
            let mut weighted_sum = 0.0;
            for (bin, value) in power.iter().enumerate().skip(1) {
                let frequency = bin as f32 * bin_hz;
                if frequency >= lower
                    && (frequency < upper
                        || (bin == fft_size / 2 && bounds[1] >= nyquist && lower < upper))
                {
                    bins += 1;
                    weighted_sum += value * one_sided_weight(bin, fft_size);
                }
            }
            // Parseval, averaged over windows, corrected for periodic Hann power.
            let window_power = if fft_size == 2 { 0.5 } else { 0.375 };
            let mean_square = (bins > 0 && windows > 0).then(|| {
                weighted_sum / (windows as f32 * (fft_size as f32).powi(2) * window_power)
            });
            SpectralBand {
                lower_hz: lower,
                upper_hz: upper.max(lower),
                mean_square,
                power_dbfs: mean_square
                    .filter(|value| *value > 0.0)
                    .map(|value| 10.0 * value.log10()),
                energy_ratio: (bins > 0 && total > 0.0).then(|| weighted_sum / total),
            }
        })
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn one_sided_weight(bin: usize, fft_size: usize) -> f32 {
    if bin == fft_size / 2 { 1.0 } else { 2.0 }
}

#[allow(clippy::cast_precision_loss)]
fn positive_band_energy(power: &[f32], fft_size: usize) -> Vec<f64> {
    (1..=fft_size / 2)
        .map(|bin| f64::from(one_sided_weight(bin, fft_size)) * f64::from(power[bin]))
        .collect()
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn spectrum_centroid(power: &[f32], fft_size: usize, sample_rate: u32) -> Option<f32> {
    if fft_size == 0 {
        return None;
    }
    let bin_hz = f64::from(sample_rate) / fft_size as f64;
    let mut weighted = 0.0_f64;
    let mut total = 0.0_f64;
    for (bin, value) in power.iter().enumerate().skip(1).take(fft_size / 2) {
        let energy = f64::from(one_sided_weight(bin, fft_size)) * f64::from(*value);
        weighted += energy * bin as f64 * bin_hz;
        total += energy;
    }
    (total > 0.0).then(|| (weighted / total) as f32)
}

fn empty_spectrum(reference_frequency_hz: Option<f32>) -> SpectrumAnalysis {
    SpectrumAnalysis {
        bands: spectral_bands(&[], 0, 0, 0),
        fft_size: 0,
        hop_size: 0,
        spectral_centroid_hz: None,
        spectral_flatness: None,
        spectral_rolloff_85_hz: None,
        spectral_rolloff_95_hz: None,
        spectral_flux_mean: None,
        spectral_flux_max: None,
        peaks: Vec::new(),
        reference_frequency_hz,
        harmonic_energy_ratio: None,
        aliasing_energy_ratio: None,
        max_spurious_peak_dbc: None,
        thd_ratio: None,
        thd_db: None,
        thd_n_ratio: None,
        thd_n_db: None,
    }
}

#[derive(Default)]
struct DistortionAnalysis {
    harmonic_energy_ratio: Option<f32>,
    aliasing_energy_ratio: Option<f32>,
    max_spurious_peak_dbc: Option<f32>,
    thd_ratio: Option<f32>,
    thd_db: Option<f32>,
    thd_n_ratio: Option<f32>,
    thd_n_db: Option<f32>,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
fn spectrum(
    audio: &RenderedAudio,
    hann: &StftAnalysis,
    reference_frequency_hz: Option<f32>,
) -> SpectrumAnalysis {
    if hann.windows == 0 {
        return empty_spectrum(reference_frequency_hz);
    }
    let fft_size = hann.fft_size;
    let sample_rate = audio.sample_rate;
    let bin_hz = f64::from(sample_rate) / fft_size as f64;
    let positive_energy = positive_band_energy(&hann.power, fft_size);
    let total_energy: f64 = positive_energy.iter().sum();
    let centroid = spectrum_centroid(&hann.power, fft_size, sample_rate);
    let spectral_flatness = (total_energy > 0.0).then(|| {
        let count = positive_energy.len() as f64;
        let arithmetic_mean = total_energy / count;
        let geometric_mean = (positive_energy
            .iter()
            .map(|energy| energy.max(SFM_POWER_FLOOR).ln())
            .sum::<f64>()
            / count)
            .exp();
        (geometric_mean / arithmetic_mean).clamp(0.0, 1.0) as f32
    });
    let rolloff = |fraction: f64| {
        if total_energy <= 0.0 {
            return None;
        }
        let target = fraction * total_energy;
        let mut cumulative = 0.0_f64;
        for (index, energy) in positive_energy.iter().enumerate() {
            cumulative += energy;
            if cumulative >= target {
                let bin = index + 1;
                return Some((bin as f64 * bin_hz) as f32);
            }
        }
        Some((positive_energy.len() as f64 * bin_hz) as f32)
    };
    let (flux_mean, flux_max) = spectral_flux(&hann.amplitudes);
    let mut candidates = (1..hann.power.len().saturating_sub(1))
        .filter(|&bin| {
            hann.power[bin] >= hann.power[bin - 1] && hann.power[bin] >= hann.power[bin + 1]
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() && total_energy > 0.0 {
        if let Some((bin, _)) = hann
            .power
            .iter()
            .enumerate()
            .skip(1)
            .max_by(|left, right| left.1.total_cmp(right.1))
        {
            candidates.push(bin);
        }
    }
    candidates.sort_by(|left, right| hann.power[*right].total_cmp(&hann.power[*left]));
    candidates.truncate(MAX_REPORTED_PEAKS);
    let strongest = candidates
        .first()
        .map(|bin| hann.power[*bin])
        .filter(|power| *power > 0.0);
    let peaks = candidates
        .iter()
        .filter_map(|bin| {
            strongest.map(|strongest| SpectralPeak {
                frequency_hz: (*bin as f64 * bin_hz) as f32,
                relative_power: hann.power[*bin] / strongest,
            })
        })
        .collect();
    let distortion = reference_frequency_hz.map_or_else(DistortionAnalysis::default, |reference| {
        let channels = audio.channels.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let blackman_harris = stft_analysis(
            &channels,
            fft_size,
            hann.hop_size,
            WindowKind::BlackmanHarris,
            false,
            false,
        );
        distortion_metrics(&blackman_harris.power, sample_rate, fft_size, reference)
    });
    SpectrumAnalysis {
        bands: spectral_bands(&hann.power, sample_rate, fft_size, hann.windows),
        fft_size,
        hop_size: hann.hop_size,
        spectral_centroid_hz: centroid,
        spectral_flatness,
        spectral_rolloff_85_hz: rolloff(0.85),
        spectral_rolloff_95_hz: rolloff(0.95),
        spectral_flux_mean: flux_mean,
        spectral_flux_max: flux_max,
        peaks,
        reference_frequency_hz,
        harmonic_energy_ratio: distortion.harmonic_energy_ratio,
        aliasing_energy_ratio: distortion.aliasing_energy_ratio,
        max_spurious_peak_dbc: distortion.max_spurious_peak_dbc,
        thd_ratio: distortion.thd_ratio,
        thd_db: distortion.thd_db,
        thd_n_ratio: distortion.thd_n_ratio,
        thd_n_db: distortion.thd_n_db,
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn spectral_flux(amplitudes: &[Vec<f32>]) -> (Option<f32>, Option<f32>) {
    if amplitudes.len() < 2 {
        return (None, None);
    }
    let mut fluxes = Vec::with_capacity(amplitudes.len() - 1);
    for pair in amplitudes.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        let previous_total: f64 = previous.iter().skip(1).map(|value| f64::from(*value)).sum();
        let current_total: f64 = current.iter().skip(1).map(|value| f64::from(*value)).sum();
        let mut squared = 0.0_f64;
        for (previous, current) in previous.iter().skip(1).zip(current.iter().skip(1)) {
            let previous = if previous_total > 0.0 {
                f64::from(*previous) / previous_total
            } else {
                0.0
            };
            let current = if current_total > 0.0 {
                f64::from(*current) / current_total
            } else {
                0.0
            };
            squared += (current - previous) * (current - previous);
        }
        fluxes.push(squared.sqrt() as f32);
    }
    let mean = fluxes.iter().map(|value| f64::from(*value)).sum::<f64>() / fluxes.len() as f64;
    let max = fluxes.iter().copied().fold(0.0_f32, f32::max);
    (Some(mean as f32), Some(max))
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
fn distortion_metrics(
    power: &[f32],
    sample_rate: u32,
    fft_size: usize,
    reference_frequency_hz: f32,
) -> DistortionAnalysis {
    let nyquist = f64::from(sample_rate) / 2.0;
    let reference = f64::from(reference_frequency_hz);
    if reference >= nyquist {
        return DistortionAnalysis::default();
    }
    let bin_hz = f64::from(sample_rate) / fft_size as f64;
    let tolerance = (4.0 * bin_hz).max(0.01 * reference);
    let last_harmonic = ((nyquist - tolerance) / reference).floor();
    if last_harmonic < 1.0 {
        return DistortionAnalysis::default();
    }
    let mut fundamental = 0.0_f64;
    let mut harmonics = 0.0_f64;
    let mut non_harmonic = 0.0_f64;
    let mut fundamental_peak = 0.0_f64;
    let mut spurious_peak = 0.0_f64;
    let mut total = 0.0_f64;
    for (bin, value) in power.iter().enumerate().skip(1).take(fft_size / 2) {
        let energy = f64::from(one_sided_weight(bin, fft_size)) * f64::from(*value);
        total += energy;
        let frequency = bin as f64 * bin_hz;
        let harmonic = (frequency / reference).round().clamp(1.0, last_harmonic);
        if (frequency - harmonic * reference).abs() <= tolerance {
            if harmonic <= 1.0 {
                fundamental += energy;
                fundamental_peak = fundamental_peak.max(f64::from(*value));
            } else {
                harmonics += energy;
            }
        } else {
            non_harmonic += energy;
            spurious_peak = spurious_peak.max(f64::from(*value));
        }
    }
    let harmonic_energy_ratio =
        (total > 0.0).then(|| ((fundamental + harmonics) / total).clamp(0.0, 1.0) as f32);
    let aliasing_energy_ratio =
        (total > 0.0).then(|| (non_harmonic / total).clamp(0.0, 1.0) as f32);
    let max_spurious_peak_dbc = (fundamental_peak > 0.0 && spurious_peak > 0.0)
        .then(|| (10.0 * (spurious_peak / fundamental_peak).log10()) as f32);
    let thd_ratio = (fundamental > 0.0).then(|| (harmonics / fundamental).sqrt() as f32);
    let thd_db = (fundamental > 0.0 && harmonics > 0.0)
        .then(|| (10.0 * (harmonics / fundamental).log10()) as f32);
    let thd_n_ratio =
        (fundamental > 0.0).then(|| ((harmonics + non_harmonic) / fundamental).sqrt() as f32);
    let thd_n_db = (fundamental > 0.0 && harmonics + non_harmonic > 0.0)
        .then(|| (10.0 * ((harmonics + non_harmonic) / fundamental).log10()) as f32);
    DistortionAnalysis {
        harmonic_energy_ratio,
        aliasing_energy_ratio,
        max_spurious_peak_dbc,
        thd_ratio,
        thd_db,
        thd_n_ratio,
        thd_n_db,
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn stereo_analysis(audio: &RenderedAudio, hann: &StftAnalysis) -> StereoAnalysis {
    let correlation = trim(stereo_correlation(audio));
    let mono_compatibility_loss_db = mono_compatibility_loss_db(audio);
    if audio.channels.len() < 2 || hann.windows == 0 {
        return StereoAnalysis {
            correlation,
            low_band_correlation: None,
            mid_high_band_correlation: None,
            mono_compatibility_loss_db,
        };
    }
    let bin_hz = f64::from(audio.sample_rate) / hann.fft_size as f64;
    let band = |lower: f64, upper: f64, include_upper: bool| {
        let (mut cross, mut left_energy, mut right_energy) = (0.0_f64, 0.0_f64, 0.0_f64);
        let mut bins = 0_usize;
        for bin in 1..=hann.fft_size / 2 {
            let frequency = bin as f64 * bin_hz;
            if frequency >= lower && (frequency < upper || (include_upper && frequency <= upper)) {
                let weight = f64::from(one_sided_weight(bin, hann.fft_size));
                cross += weight * hann.cross_spectrum[bin];
                left_energy += weight * hann.left_energy[bin];
                right_energy += weight * hann.right_energy[bin];
                bins += 1;
            }
        }
        let denominator = (left_energy * right_energy).sqrt();
        (bins > 0 && denominator > 0.0).then(|| ((cross / denominator).clamp(-1.0, 1.0)) as f32)
    };
    StereoAnalysis {
        correlation,
        low_band_correlation: band(
            f64::from(STEREO_LOW_BAND_MIN_HZ),
            f64::from(STEREO_LOW_BAND_MAX_HZ),
            false,
        ),
        mid_high_band_correlation: band(
            f64::from(STEREO_LOW_BAND_MAX_HZ),
            f64::from(audio.sample_rate) / 2.0,
            true,
        ),
        mono_compatibility_loss_db,
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn temporal_segments(
    audio: &RenderedAudio,
    activity: &ActivityAnalysis,
    fft_cap: usize,
) -> Option<TemporalSegmentAnalysis> {
    let (first, peak, last) = (
        activity.first_frame?,
        activity.peak_frame?,
        activity.last_frame?,
    );
    let end = (last + 1).min(audio.frames());
    let attack_end = (peak + 1).min(end);
    let block_frames =
        ((f64::from(audio.sample_rate) * SEGMENT_RMS_WINDOW_SECONDS).round() as usize).max(1);
    let mut blocks = Vec::new();
    let mut maximum_rms = 0.0_f64;
    let mut start = first;
    while start < end {
        let stop = (start + block_frames).min(end);
        let rms = region_rms(audio, start, stop);
        maximum_rms = maximum_rms.max(rms);
        blocks.push((start, stop, rms));
        start = stop;
    }
    let release_threshold = maximum_rms * RELEASE_THRESHOLD_RATIO;
    let mut release_start = attack_end;
    for (start, stop, rms) in &blocks {
        if *start > peak && *rms >= release_threshold {
            release_start = *stop;
        }
    }
    release_start = release_start.clamp(attack_end, end);
    let attack = segment_metrics(audio, first, attack_end, fft_cap);
    let sustain = (attack_end < release_start)
        .then(|| segment_metrics(audio, attack_end, release_start, fft_cap));
    let release =
        (release_start < end).then(|| segment_metrics(audio, release_start, end, fft_cap));
    Some(TemporalSegmentAnalysis {
        attack,
        sustain,
        release,
    })
}

#[allow(clippy::cast_precision_loss)]
fn region_rms(audio: &RenderedAudio, start: usize, end: usize) -> f64 {
    let mut sum_squares = 0.0_f64;
    let mut count = 0_usize;
    for channel in &audio.channels {
        for sample in &channel[start..end] {
            if sample.is_finite() {
                sum_squares += f64::from(*sample) * f64::from(*sample);
                count += 1;
            }
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum_squares / count as f64).sqrt()
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn segment_metrics(
    audio: &RenderedAudio,
    start: usize,
    end: usize,
    fft_cap: usize,
) -> SegmentMetrics {
    let mut peak = 0.0_f32;
    let mut sum_squares = 0.0_f64;
    let mut count = 0_usize;
    for channel in &audio.channels {
        for sample in &channel[start..end] {
            if !sample.is_finite() {
                continue;
            }
            peak = peak.max(sample.abs());
            sum_squares += f64::from(*sample) * f64::from(*sample);
            count += 1;
        }
    }
    let rms = if count == 0 {
        0.0
    } else {
        (sum_squares / count as f64).sqrt() as f32
    };
    let length = end - start;
    let spectral_centroid_hz = largest_power_of_two(length)
        .filter(|size| *size >= 2)
        .and_then(|size| {
            let fft_size = size.min(fft_cap);
            let channels = audio
                .channels
                .iter()
                .map(|channel| &channel[start..end])
                .collect::<Vec<_>>();
            let stft = stft_analysis(
                &channels,
                fft_size,
                fft_size / 2,
                WindowKind::Hann,
                false,
                false,
            );
            (stft.windows > 0)
                .then(|| spectrum_centroid(&stft.power, fft_size, audio.sample_rate))
                .flatten()
        });
    SegmentMetrics {
        start_frame: start,
        end_frame: end,
        duration_seconds: duration_seconds(length, audio.sample_rate),
        peak_dbfs: dbfs(peak),
        rms_dbfs: dbfs(rms),
        spectral_centroid_hz,
    }
}
#[cfg(test)]
mod tests {
    use super::{AudioAnalysisError, AudioAnalysisOptions, RenderedAudio, analyze_rendered_audio};

    const SAMPLE_RATE: u32 = 48_000;

    fn components(frames: usize, parts: &[(f32, f32)]) -> Vec<f32> {
        (0..frames)
            .map(|frame| {
                parts
                    .iter()
                    .map(|(frequency, amplitude)| {
                        #[allow(clippy::cast_precision_loss)]
                        let phase =
                            std::f32::consts::TAU * frequency * frame as f32 / SAMPLE_RATE as f32;
                        amplitude * phase.sin()
                    })
                    .sum()
            })
            .collect()
    }

    fn mono(samples: Vec<f32>) -> RenderedAudio {
        RenderedAudio {
            sample_rate: SAMPLE_RATE,
            channels: vec![samples],
        }
    }

    fn stereo(left: Vec<f32>, right: Vec<f32>) -> RenderedAudio {
        RenderedAudio {
            sample_rate: SAMPLE_RATE,
            channels: vec![left, right],
        }
    }

    fn analyze(audio: &RenderedAudio, options: AudioAnalysisOptions) -> super::AudioAnalysis {
        analyze_rendered_audio(audio, options).expect("analysis succeeds")
    }

    fn deterministic_noise(frames: usize, amplitude: f32) -> Vec<f32> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        (0..frames)
            .map(|_| {
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut value = state;
                value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                value ^= value >> 31;
                #[allow(clippy::cast_precision_loss)]
                let unit = (value >> 40) as f32 / (1_u32 << 24) as f32;
                amplitude * (2.0 * unit - 1.0)
            })
            .collect()
    }

    #[test]
    fn non_finite_samples_do_not_poison_stereo_correlation_or_other_metrics() {
        let sine = components(8_192, &[(440.0, 0.5)]);
        let mut left = sine.clone();
        let mut right = sine;
        left[100] = f32::NAN;
        right[200] = f32::INFINITY;

        let analysis = analyze(&stereo(left, right), AudioAnalysisOptions::default());

        assert!(!analysis.finite);
        let correlation = analysis.stereo.correlation.expect("finite pairs remain");
        assert!((correlation - 1.0).abs() < 1.0e-4);
        assert!(analysis.level.rms.is_finite());
        assert!(analysis.spectrum.spectral_centroid_hz.is_some());
    }

    #[test]
    fn reference_analysis_distinguishes_pure_sine_harmonics_and_aliasing() {
        let frames = 16_384;
        let options = AudioAnalysisOptions {
            reference_frequency_hz: Some(1_000.0),
            max_fft_size: None,
        };
        let pure = analyze(&mono(components(frames, &[(1_000.0, 0.5)])), options);
        let harmonics = analyze(
            &mono(components(
                frames,
                &[
                    (1_000.0, 0.5),
                    (2_000.0, 0.05),
                    (3_000.0, 0.5 * 10.0_f32.powf(-26.0 / 20.0)),
                ],
            )),
            options,
        );
        let spurious = analyze(
            &mono(components(
                frames,
                &[(1_000.0, 0.5), (2_350.0, 0.5 * 10.0_f32.powf(-30.0 / 20.0))],
            )),
            options,
        );

        assert!(pure.spectrum.aliasing_energy_ratio.expect("aliasing") < 1.0e-4);
        assert!(pure.spectrum.thd_db.is_none_or(|thd| thd < -60.0));
        let thd = harmonics.spectrum.thd_db.expect("harmonic distortion");
        assert!((thd + 19.03).abs() < 0.5, "thd_db was {thd}");
        assert!(harmonics.spectrum.aliasing_energy_ratio.expect("aliasing") < 1.0e-3);
        let sfdr = spurious.spectrum.max_spurious_peak_dbc.expect("sfdr");
        assert!((sfdr + 30.0).abs() < 1.0, "sfdr was {sfdr}");
        assert!(
            spurious.spectrum.thd_n_db.expect("thd+n") > spurious.spectrum.thd_db.expect("thd")
        );
    }

    #[test]
    fn third_order_continuity_ignores_high_freq_sine_and_catches_subtle_clicks() {
        let steady = mono(components(4_096, &[(10_000.0, 0.8)]));
        let mut clicked = components(4_096, &[(440.0, 0.05)]);
        for sample in &mut clicked[2_048..] {
            *sample += 0.05;
        }

        let steady = analyze(&steady, AudioAnalysisOptions::default());
        let clicked = analyze(&mono(clicked), AudioAnalysisOptions::default());

        assert_eq!(steady.continuity.discontinuity_count, 0);
        assert_eq!(clicked.continuity.discontinuity_count, 1);
        assert_eq!(clicked.continuity.first_discontinuity_frames, vec![2_048]);
        assert!(clicked.continuity.max_discontinuity_ratio > 8.0);
    }

    #[test]
    fn spectral_shape_metrics_separate_pure_tone_from_white_noise_and_track_flux() {
        let frames = 32_768;
        let tone = analyze(
            &mono(components(frames, &[(1_000.0, 0.5)])),
            AudioAnalysisOptions::default(),
        );
        let noise = analyze(
            &mono(deterministic_noise(frames, 0.5)),
            AudioAnalysisOptions::default(),
        );
        let mut switched = components(frames, &[(440.0, 0.5)]);
        switched[frames / 2..].copy_from_slice(&components(frames / 2, &[(4_000.0, 0.5)]));
        let switched = analyze(&mono(switched), AudioAnalysisOptions::default());

        assert!(tone.spectrum.spectral_flatness.expect("flatness") < 0.05);
        assert!((tone.spectrum.spectral_rolloff_85_hz.expect("rolloff") - 1_000.0).abs() < 50.0);
        assert!(tone.spectrum.spectral_flux_mean.expect("flux") < 0.05);
        assert!(noise.spectrum.spectral_flatness.expect("flatness") > 0.5);
        assert!(noise.spectrum.spectral_rolloff_95_hz.expect("rolloff") > 20_000.0);
        assert!(switched.spectrum.spectral_flux_max.expect("flux") > 0.5);
    }

    #[test]
    fn stereo_band_correlation_and_mono_loss_detect_low_end_phase_inversion() {
        let frames = 16_384;
        let low = components(frames, &[(60.0, 0.25)]);
        let high = components(frames, &[(1_000.0, 0.25)]);
        let mixed = stereo(
            low.iter()
                .zip(&high)
                .map(|(low, high)| low + high)
                .collect(),
            low.iter()
                .zip(&high)
                .map(|(low, high)| -low + high)
                .collect(),
        );
        let inverted = components(frames, &[(440.0, 0.5)]);
        let inverted = stereo(inverted.clone(), inverted.iter().map(|v| -v).collect());

        let mixed = analyze(&mixed, AudioAnalysisOptions::default());
        let inverted = analyze(&inverted, AudioAnalysisOptions::default());

        assert!(mixed.stereo.low_band_correlation.expect("low band") < -0.95);
        assert!(mixed.stereo.mid_high_band_correlation.expect("mid band") > 0.95);
        let loss = mixed.stereo.mono_compatibility_loss_db.expect("mono loss");
        assert!((loss + 3.01).abs() < 0.3, "mono loss was {loss}");
        assert_eq!(inverted.stereo.mono_compatibility_loss_db, Some(-120.0));
    }

    #[test]
    fn level_analysis_measures_true_peak_intersample_overshoot_and_lufs() {
        let frames = SAMPLE_RATE as usize;
        let overshoot = (0..frames)
            .map(|frame| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 12_000.0 * frame as f32 / SAMPLE_RATE as f32
                    + std::f32::consts::FRAC_PI_4;
                phase.sin()
            })
            .collect::<Vec<_>>();
        let quiet = components(frames, &[(1_000.0, 0.1)]);

        let overshoot = analyze(&mono(overshoot), AudioAnalysisOptions::default());
        let quiet = analyze(
            &stereo(quiet.clone(), quiet),
            AudioAnalysisOptions::default(),
        );

        assert!(overshoot.level.true_peak > overshoot.level.peak + 0.25);
        assert!(
            overshoot.level.true_peak_dbtp.expect("true peak")
                > overshoot.level.peak_dbfs.expect("peak") + 2.5
        );
        let lufs = quiet.level.integrated_lufs.expect("integrated loudness");
        assert!((lufs + 20.0).abs() < 1.5, "lufs was {lufs}");
    }

    #[test]
    fn temporal_segments_measure_attack_sustain_and_release_profiles() {
        let frames = SAMPLE_RATE as usize;
        let attack_frames = frames / 10;
        let sustain_frames = frames * 6 / 10;
        let release_end = frames * 9 / 10;
        let samples = (0..frames)
            .map(|frame| {
                #[allow(clippy::cast_precision_loss)]
                let time = frame as f32 / SAMPLE_RATE as f32;
                if frame < attack_frames {
                    #[allow(clippy::cast_precision_loss)]
                    let envelope = frame as f32 / attack_frames as f32;
                    envelope * (std::f32::consts::TAU * 4_000.0 * time).sin()
                } else if frame < sustain_frames {
                    0.5 * (std::f32::consts::TAU * 400.0 * time).sin()
                } else if frame < release_end {
                    #[allow(clippy::cast_precision_loss)]
                    let decay =
                        (-((frame - sustain_frames) as f32) / (0.09 * SAMPLE_RATE as f32)).exp();
                    0.5 * decay * (std::f32::consts::TAU * 400.0 * time).sin()
                } else {
                    0.0
                }
            })
            .collect::<Vec<_>>();

        let analysis = analyze(&mono(samples), AudioAnalysisOptions::default());

        let segments = analysis.segments.expect("temporal segments");
        assert!(
            segments
                .attack
                .spectral_centroid_hz
                .expect("attack centroid")
                > 2_000.0
        );
        let sustain = segments.sustain.expect("sustain segment");
        assert!(sustain.spectral_centroid_hz.expect("sustain centroid") < 600.0);
        let release = segments.release.expect("release segment");
        assert!(release.duration_seconds > 0.1);
    }

    #[test]
    fn max_fft_size_option_controls_low_frequency_resolution_and_rejects_invalid_values() {
        let signal = mono(components(32_768, &[(50.0, 0.5)]));

        let default = analyze(&signal, AudioAnalysisOptions::default());
        let reduced = analyze(
            &signal,
            AudioAnalysisOptions {
                reference_frequency_hz: None,
                max_fft_size: Some(8_192),
            },
        );

        assert_eq!(default.spectrum.fft_size, 16_384);
        assert_eq!(reduced.spectrum.fft_size, 8_192);
        for max_fft_size in [0, 32, 1_000, 131_072] {
            assert_eq!(
                analyze_rendered_audio(
                    &signal,
                    AudioAnalysisOptions {
                        reference_frequency_hz: None,
                        max_fft_size: Some(max_fft_size),
                    },
                ),
                Err(AudioAnalysisError::InvalidFftSize)
            );
        }
    }

    #[test]
    fn silence_reports_undefined_metrics_and_no_segments() {
        let analysis = analyze(
            &stereo(vec![0.0; 32], vec![0.0; 32]),
            AudioAnalysisOptions::default(),
        );

        assert!(analysis.finite);
        assert!(analysis.level.peak.abs() < f32::EPSILON);
        assert!(analysis.level.rms.abs() < f32::EPSILON);
        assert_eq!(analysis.level.true_peak, 0.0);
        assert_eq!(analysis.level.integrated_lufs, None);
        assert_eq!(analysis.activity.first_frame, None);
        assert_eq!(analysis.activity.peak_frame, None);
        assert_eq!(analysis.stereo.correlation, None);
        assert_eq!(analysis.stereo.mono_compatibility_loss_db, None);
        assert_eq!(analysis.spectrum.fft_size, 32);
        assert_eq!(analysis.spectrum.hop_size, 16);
        assert_eq!(analysis.spectrum.spectral_flatness, None);
        assert_eq!(analysis.segments, None);
        assert!(
            analysis
                .spectrum
                .bands
                .iter()
                .all(|band| band.power_dbfs.is_none() && band.energy_ratio.is_none())
        );
    }

    #[test]
    fn bands_partition_boundary_bins_and_clip_to_nyquist() {
        let power = vec![1.0; 9];
        let bands = super::spectral_bands(&power, 240, 16, 1);
        assert!((bands[1].upper_hz - 120.0).abs() < f32::EPSILON);
        assert!(
            (bands
                .iter()
                .filter_map(|band| band.energy_ratio)
                .sum::<f32>()
                - 13.0 / 15.0)
                .abs()
                < 1.0e-6
        );
        assert!(bands[2..].iter().all(|band| band.mean_square.is_none()));
        let empty = super::spectral_bands(&[], 48_000, 0, 0);
        assert!(empty.iter().all(|band| band.mean_square.is_none()));
    }
}
