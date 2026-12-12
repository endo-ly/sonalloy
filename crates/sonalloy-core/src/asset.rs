use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::SequentialSliceOfVecs,
};
use sha2::{Digest, Sha256};
use symphonia::core::audio::sample::SampleFormat;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F64BE, CODEC_ID_PCM_F64LE,
};
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType, probe::Hint};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use thiserror::Error;

use crate::correlation::zero_mean_correlation;
use crate::definition::{AssetReference, MonoChannelMode, SampleNormalizationMeasure};
use crate::runtime::dsp::{OCTAVE_CROSSFADE_WIDTH, octave_crossfade};
use crate::runtime::interpolation::cubic_interpolate;

const DOWNMIX_PHASE_CORRELATION_WARNING_THRESHOLD: f32 = -0.5;
const RMS_ACTIVE_BLOCK_SECONDS: f64 = 0.010;
const RMS_ACTIVE_ABSOLUTE_GATE_DBFS: f64 = -70.0;
const RMS_ACTIVE_RELATIVE_GATE_DB: f64 = -20.0;

/// Audio metadata retained with a prepared sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleMetadata {
    /// Source sample rate before resampling.
    pub source_sample_rate: u32,
    /// Number of source channels before preparation.
    pub source_channels: usize,
    /// Source bit depth of the WAV sample format.
    pub bits_per_sample: Option<u32>,
    /// Number of source frames before resampling.
    pub source_frames: usize,
}

/// Planar channels prepared for one engine sample rate.
#[derive(Debug, Clone, PartialEq)]
pub enum PreparedAudioChannels {
    /// One channel of prepared audio.
    Mono {
        /// Prepared mono samples shared by all voices.
        samples: Arc<[f32]>,
    },
    /// Two independent channels of prepared audio.
    Stereo {
        /// Prepared left samples shared by all voices.
        left: Arc<[f32]>,
        /// Prepared right samples shared by all voices.
        right: Arc<[f32]>,
    },
}

/// Planar channels prepared for convolution.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PreparedConvolutionChannels {
    /// One response shared by both output channels.
    Mono { samples: Arc<[f32]> },
    /// Independent left and right responses.
    Stereo { left: Arc<[f32]>, right: Arc<[f32]> },
    /// True-stereo LL, LR, RL, and RR responses.
    Quad {
        ll: Arc<[f32]>,
        lr: Arc<[f32]>,
        rl: Arc<[f32]>,
        rr: Arc<[f32]>,
    },
}

/// Immutable convolution audio prepared for one engine sample rate.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedConvolutionAsset {
    pub(crate) sample_rate: f64,
    pub(crate) frames: usize,
    pub(crate) source_metadata: SampleMetadata,
    pub(crate) channels: PreparedConvolutionChannels,
}

/// Immutable audio prepared for one engine sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedAudio {
    /// Sample rate of the prepared channels.
    pub sample_rate: f64,
    /// Number of prepared frames in every channel.
    pub frames: usize,
    /// Metadata from the source asset.
    pub source_metadata: SampleMetadata,
    /// Mono or stereo planar samples shared by all voices.
    pub channels: PreparedAudioChannels,
}

/// Region and wrap mode for one band-limited read.
#[derive(Clone, Copy)]
pub(crate) struct MipReadRegion {
    start_frame: usize,
    end_frame: usize,
    wrap: bool,
}

impl MipReadRegion {
    pub(crate) fn new(start_frame: usize, end_frame: usize, wrap: bool) -> Self {
        Self {
            start_frame,
            end_frame,
            wrap,
        }
    }
}

/// One side of a prepared channel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioChannel {
    /// The mono channel or the left side of a stereo pair.
    Left,
    /// The right side of a stereo pair.
    Right,
}

/// Octave mipmap pyramid owned by generators that play audio at a variable rate.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedAudioMipmaps {
    channels: MipmapChannels,
}

#[derive(Debug, Clone, PartialEq)]
enum MipmapChannels {
    Mono(Box<[Arc<[f32]>]>),
    Stereo(Box<[Arc<[f32]>]>, Box<[Arc<[f32]>]>),
}

const MAX_AUDIO_MIP_LEVELS: usize = 7;
const MIN_MIP_LEVEL_FRAMES: usize = 64;
const MIP_FILTER_HALF_LENGTH: usize = 31;
const MIP_FILTER_CUTOFF: f64 = 0.22;
const MIP_FILTER_KAISER_BETA: f64 = 8.5;

impl PreparedAudio {
    /// Assemble prepared channels from a derived or decoded source.
    #[must_use]
    pub fn new(
        sample_rate: f64,
        source_metadata: SampleMetadata,
        channels: PreparedAudioChannels,
    ) -> Self {
        let frames = channels.frame_count();
        Self {
            sample_rate,
            frames,
            source_metadata,
            channels,
        }
    }
}

/// Prepared audio paired with the octave pyramid used for band-limited reads.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedAudioSource {
    audio: Arc<PreparedAudio>,
    mipmaps: Arc<PreparedAudioMipmaps>,
}

impl PreparedAudioSource {
    pub(crate) fn new(audio: Arc<PreparedAudio>, mipmaps: Arc<PreparedAudioMipmaps>) -> Self {
        Self { audio, mipmaps }
    }

    /// Read both channels at one position, duplicating mono into both sides.
    pub(crate) fn read_frame(
        &self,
        position: f64,
        playback_ratio: f64,
        region: MipReadRegion,
    ) -> (f32, f32) {
        let left = self.mipmaps.sample_bandlimited(
            &self.audio,
            AudioChannel::Left,
            position,
            playback_ratio,
            region,
        );
        let right = if matches!(self.audio.channels, PreparedAudioChannels::Stereo { .. }) {
            self.mipmaps.sample_bandlimited(
                &self.audio,
                AudioChannel::Right,
                position,
                playback_ratio,
                region,
            )
        } else {
            left
        };
        (left, right)
    }

    /// Return the prepared audio shared by all users of this source.
    #[must_use]
    pub fn audio(&self) -> &PreparedAudio {
        &self.audio
    }
}

impl PreparedAudioChannels {
    /// Return the channel length shared by every channel.
    fn frame_count(&self) -> usize {
        match self {
            Self::Mono { samples } => samples.len(),
            Self::Stereo { left, .. } => left.len(),
        }
    }
}

impl PreparedAudioMipmaps {
    /// Build the octave pyramid for one prepared source.
    pub(crate) fn new(audio: &PreparedAudio) -> Self {
        let channels = match &audio.channels {
            PreparedAudioChannels::Mono { samples } => {
                MipmapChannels::Mono(build_mip_levels(samples).into_boxed_slice())
            }
            PreparedAudioChannels::Stereo { left, right } => MipmapChannels::Stereo(
                build_mip_levels(left).into_boxed_slice(),
                build_mip_levels(right).into_boxed_slice(),
            ),
        };
        Self { channels }
    }

    /// Read `channel` of `audio` at `position` with anti-aliasing for `playback_ratio`.
    pub(crate) fn sample_bandlimited(
        &self,
        audio: &PreparedAudio,
        channel: AudioChannel,
        position: f64,
        playback_ratio: f64,
        region: MipReadRegion,
    ) -> f32 {
        let (lower, upper, mix) = self.mip_level_blend(playback_ratio);
        let lower_sample = self.level_sample(audio, channel, lower, position, region);
        if upper == lower || mix <= 0.0 {
            return lower_sample;
        }
        let upper_sample = self.level_sample(audio, channel, upper, position, region);
        lower_sample + (upper_sample - lower_sample) * mix
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn mip_level_blend(&self, playback_ratio: f64) -> (usize, usize, f32) {
        let ratio = playback_ratio.abs();
        let max_level = match &self.channels {
            MipmapChannels::Mono(levels) => levels.len(),
            MipmapChannels::Stereo(left, _) => left.len(),
        };
        if ratio <= 1.0 || max_level == 0 {
            return (0, 0, 0.0);
        }
        let position = ratio.log2().min(max_level as f64);
        let safe_level = position.ceil() as usize;
        let distance = position - (safe_level - 1) as f64;
        if distance >= OCTAVE_CROSSFADE_WIDTH {
            return (safe_level, safe_level, 0.0);
        }
        (safe_level - 1, safe_level, octave_crossfade(distance))
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn level_sample(
        &self,
        audio: &PreparedAudio,
        channel: AudioChannel,
        level: usize,
        position: f64,
        region: MipReadRegion,
    ) -> f32 {
        let scale = 2.0_f64.powi(-(level as i32));
        let samples = if level == 0 {
            base_channel(audio, channel)
        } else {
            &self.levels(channel)[level - 1]
        };
        let bounds = scaled_region(region, scale);
        cubic_channel_sample(samples, position * scale, bounds, region.wrap)
    }

    fn levels(&self, channel: AudioChannel) -> &[Arc<[f32]>] {
        match (&self.channels, channel) {
            (MipmapChannels::Mono(levels), _) => levels,
            (MipmapChannels::Stereo(left, _), AudioChannel::Left) => left,
            (MipmapChannels::Stereo(_, right), AudioChannel::Right) => right,
        }
    }
}

/// Map a base-rate region onto a mip level.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn scaled_region(region: MipReadRegion, scale: f64) -> Range<usize> {
    let start = (region.start_frame as f64 * scale).floor() as usize;
    let end = (region.end_frame as f64 * scale).ceil() as usize;
    start..end
}

fn base_channel(audio: &PreparedAudio, channel: AudioChannel) -> &[f32] {
    match (&audio.channels, channel) {
        (PreparedAudioChannels::Mono { samples }, _) => samples,
        (PreparedAudioChannels::Stereo { left, .. }, AudioChannel::Left) => left,
        (PreparedAudioChannels::Stereo { right, .. }, AudioChannel::Right) => right,
    }
}

fn build_mip_levels(samples: &[f32]) -> Vec<Arc<[f32]>> {
    let mut levels = Vec::new();
    let mut previous: Arc<[f32]> = Arc::from(samples.to_vec().into_boxed_slice());
    for _ in 1..MAX_AUDIO_MIP_LEVELS {
        if previous.len() < MIN_MIP_LEVEL_FRAMES {
            break;
        }
        let next: Arc<[f32]> = Arc::from(decimate_channel(&previous).into_boxed_slice());
        levels.push(Arc::clone(&next));
        previous = next;
    }
    levels
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
fn decimate_channel(samples: &[f32]) -> Vec<f32> {
    static TAPS: std::sync::LazyLock<Vec<f32>> = std::sync::LazyLock::new(half_band_taps);
    let taps = &*TAPS;
    let length = samples.len();
    let output_length = length.div_ceil(2);
    let mut output = Vec::with_capacity(output_length);
    for index in 0..output_length {
        let center = 2 * index;
        let mut sum = 0.0_f64;
        for (tap_index, tap) in taps.iter().enumerate() {
            let offset = tap_index as isize - MIP_FILTER_HALF_LENGTH as isize;
            let source = (center as isize + offset).clamp(0, length as isize - 1) as usize;
            sum += f64::from(*tap) * f64::from(samples[source]);
        }
        output.push(sum as f32);
    }
    output
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss
)]
fn half_band_taps() -> Vec<f32> {
    let half = MIP_FILTER_HALF_LENGTH as isize;
    let mut taps = Vec::with_capacity(2 * MIP_FILTER_HALF_LENGTH + 1);
    let mut sum = 0.0_f64;
    for index in -half..=half {
        let ratio = index as f64 / half as f64;
        let window = kaiser_window(ratio, MIP_FILTER_KAISER_BETA);
        let sinc = if index == 0 {
            2.0 * MIP_FILTER_CUTOFF
        } else {
            let argument = 2.0 * std::f64::consts::PI * MIP_FILTER_CUTOFF * index as f64;
            (argument.sin() / std::f64::consts::PI) / index as f64
        };
        let tap = sinc * window;
        sum += tap;
        taps.push(tap);
    }
    taps.into_iter().map(|tap| (tap / sum) as f32).collect()
}

fn kaiser_window(ratio: f64, beta: f64) -> f64 {
    let argument = 1.0 - ratio * ratio;
    if argument <= 0.0 {
        return 0.0;
    }
    bessel_i0(beta * argument.sqrt()) / bessel_i0(beta)
}

fn bessel_i0(value: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    for order in 1..=24 {
        let factor = value / (2.0 * f64::from(order));
        term *= factor * factor;
        sum += term;
        if term < sum * 1.0e-12 {
            break;
        }
    }
    sum
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
fn cubic_channel_sample(samples: &[f32], position: f64, bounds: Range<usize>, wrap: bool) -> f32 {
    let base = position.floor() as isize;
    let fraction = position.fract() as f32;
    let first = bounds.start as isize;
    let last = bounds.end as isize - 1;
    let index = |offset: isize| {
        let index = base + offset;
        let index = if wrap {
            first + (index - first).rem_euclid(last - first + 1)
        } else {
            index.clamp(first, last)
        };
        samples[index as usize]
    };
    cubic_interpolate(index(-1), index(0), index(1), index(2), fraction)
}

/// Failure while decoding or preparing an external audio file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioFileError {
    /// The file could not be decoded or resampled.
    #[error("audio file preparation failed: {0}")]
    Preparation(String),
}

impl PreparedAudio {
    /// Return the number of prepared channels.
    #[must_use]
    pub fn channel_count(&self) -> usize {
        match &self.channels {
            PreparedAudioChannels::Mono { .. } => 1,
            PreparedAudioChannels::Stereo { .. } => 2,
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub(crate) fn measure_audio_region(
    audio: &PreparedAudio,
    start_frame: usize,
    end_frame: usize,
    measure: SampleNormalizationMeasure,
) -> Option<f64> {
    if start_frame >= end_frame || end_frame > audio.frames {
        return None;
    }
    let (first, second) = match &audio.channels {
        PreparedAudioChannels::Mono { samples } => (samples.as_ref(), None),
        PreparedAudioChannels::Stereo { left, right } => (left.as_ref(), Some(right.as_ref())),
    };
    if first.len() < end_frame || second.is_some_and(|channel| channel.len() < end_frame) {
        return None;
    }
    let first = &first[start_frame..end_frame];
    let second = second.map(|channel| &channel[start_frame..end_frame]);
    let mut peak = 0.0_f64;
    for frame in 0..first.len() {
        let first_value = f64::from(first[frame]);
        let second_value = second.map_or(0.0, |channel| f64::from(channel[frame]));
        if !first_value.is_finite() || !second_value.is_finite() {
            return None;
        }
        peak = peak.max(first_value.abs().max(second_value.abs()));
    }
    if peak == 0.0 {
        return None;
    }
    if measure == SampleNormalizationMeasure::Peak {
        return Some(peak);
    }

    let absolute_gate = 10.0_f64.powf(RMS_ACTIVE_ABSOLUTE_GATE_DBFS / 10.0);
    let relative_ratio = 10.0_f64.powf(RMS_ACTIVE_RELATIVE_GATE_DB / 10.0);
    let block_frames = (audio.sample_rate * RMS_ACTIVE_BLOCK_SECONDS)
        .round()
        .max(1.0) as usize;
    let blocks = block_powers(first, second, block_frames);
    let first_gate = blocks
        .iter()
        .filter(|block| block.power >= absolute_gate)
        .fold((0.0_f64, 0_usize), |(square, count), block| {
            (square + block.square, count + block.count)
        });
    if first_gate.1 == 0 {
        return None;
    }
    let relative_gate = first_gate.0 / first_gate.1 as f64 * relative_ratio;
    let active = blocks
        .iter()
        .filter(|block| block.power >= relative_gate)
        .fold((0.0_f64, 0_usize), |(square, count), block| {
            (square + block.square, count + block.count)
        });
    if active.1 == 0 {
        return None;
    }
    let rms = (active.0 / active.1 as f64).sqrt();
    (rms.is_finite() && rms > 0.0).then_some(rms)
}

struct BlockPower {
    power: f64,
    square: f64,
    count: usize,
}

#[allow(clippy::cast_precision_loss)]
fn block_powers(first: &[f32], second: Option<&[f32]>, block_frames: usize) -> Vec<BlockPower> {
    (0..first.len())
        .step_by(block_frames)
        .map(|start| {
            let end = (start + block_frames).min(first.len());
            let mut square = 0.0_f64;
            let mut count = 0_usize;
            for frame in start..end {
                let first_value = f64::from(first[frame]);
                square += first_value * first_value;
                count += 1;
                if let Some(channel) = second {
                    let second_value = f64::from(channel[frame]);
                    square += second_value * second_value;
                    count += 1;
                }
            }
            BlockPower {
                power: square / count as f64,
                square,
                count,
            }
        })
        .collect()
}

/// Decode and prepare an external WAV file for one engine sample rate.
///
/// External render inputs do not use Definition asset hash semantics.
///
/// # Errors
///
/// Returns an error when the file cannot be decoded, has unsupported channels, or cannot be
/// resampled to the requested sample rate.
pub fn prepare_audio_file(
    path: &Path,
    target_sample_rate: f64,
) -> Result<PreparedAudio, AudioFileError> {
    let reference = AssetReference {
        path: path.to_string_lossy().into_owned(),
        sha256: None,
    };
    let prepared = prepare_asset(&reference, Path::new(""), target_sample_rate)
        .map_err(|error| AudioFileError::Preparation(error.to_string()))?;
    Ok((*prepared.audio).clone())
}

/// Source WAV properties obtained without decoding audio packets.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioFileMetadata {
    /// Original sample rate.
    pub sample_rate: u32,
    /// Original channel count.
    pub channels: usize,
    /// Bit depth reported by the container.
    pub bits_per_sample: Option<u32>,
    /// Exact frame count when supplied by the container.
    pub frames: Option<u64>,
    /// Duration derived from the exact frame count, when available.
    pub duration_seconds: Option<f64>,
}

/// Read WAV metadata without decoding samples or computing a file hash.
///
/// # Errors
/// Returns an error for unreadable files or unsupported WAV encodings.
pub fn read_audio_file_metadata(path: &Path) -> Result<AudioFileMetadata, AudioFileError> {
    open_wav(path)
        .map(|source| source.metadata)
        .map_err(|error| AudioFileError::Preparation(error.to_string()))
}

/// Decode a WAV at its original sample rate and channel layout.
///
/// # Errors
/// Returns an error for unreadable, unsupported, empty, or non-finite WAV data.
pub fn read_audio_file(path: &Path) -> Result<crate::RenderedAudio, AudioFileError> {
    let decoded =
        decode_wav(path).map_err(|error| AudioFileError::Preparation(error.to_string()))?;
    Ok(crate::RenderedAudio {
        sample_rate: decoded.sample_rate,
        channels: (0..decoded.channels)
            .map(|channel| {
                decoded
                    .samples
                    .iter()
                    .skip(channel)
                    .step_by(decoded.channels)
                    .copied()
                    .collect()
            })
            .collect(),
    })
}

/// Result of resolving and preparing one asset.
#[derive(Debug, Clone)]
pub(crate) struct PreparedAsset {
    /// Prepared audio data.
    pub audio: Arc<PreparedAudio>,
    source: Arc<std::sync::OnceLock<Arc<PreparedAudioSource>>>,
}

impl PreparedAsset {
    /// Return the shared source and octave pyramid, building the pyramid on first use.
    pub(crate) fn source(&self) -> Arc<PreparedAudioSource> {
        Arc::clone(self.source.get_or_init(|| {
            Arc::new(PreparedAudioSource::new(
                Arc::clone(&self.audio),
                Arc::new(PreparedAudioMipmaps::new(&self.audio)),
            ))
        }))
    }
}

/// Asset preparation failure classified for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum AssetError {
    /// The file could not be found or opened.
    #[error("asset not found: {0}")]
    NotFound(String),
    /// The file digest differs from the Definition.
    #[error("asset hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },
    /// The file format or decoded signal is unsupported.
    #[error("asset decode failed: {0}")]
    Decode(String),
    /// Sample-rate conversion failed.
    #[error("asset resample failed: {0}")]
    Resample(String),
}

/// Warning emitted during mono asset preparation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DownmixPhaseWarning {
    /// Measured broadband L/R zero-mean correlation in `[-1.0, 1.0]`.
    pub(crate) correlation: f32,
}

/// Immutable mono audio decoded without changing its source sample rate.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MonoAudioAsset {
    pub(crate) sample_rate: u32,
    pub(crate) channels: usize,
    pub(crate) bits_per_sample: Option<u32>,
    pub(crate) source_frames: usize,
    pub(crate) samples: Vec<f32>,
    pub(crate) phase_warning: Option<DownmixPhaseWarning>,
}

pub(crate) fn prepare_asset(
    reference: &AssetReference,
    definition_base_dir: &Path,
    target_sample_rate: f64,
) -> Result<PreparedAsset, AssetError> {
    let decoded = load_audio(reference, definition_base_dir)?;
    let source_metadata = SampleMetadata {
        source_sample_rate: decoded.sample_rate,
        source_channels: decoded.channels,
        bits_per_sample: decoded.bits_per_sample,
        source_frames: decoded.source_frames,
    };
    let channels = prepare_channels(
        &decoded.samples,
        decoded.channels,
        f64::from(decoded.sample_rate),
        target_sample_rate,
    )?;
    if matches!(&channels, PreparedAudioChannels::Stereo { left, right } if left.len() != right.len())
    {
        return Err(AssetError::Resample(
            "stereo channels have different prepared frame counts".to_owned(),
        ));
    }
    if channels.frame_count() == 0 {
        return Err(AssetError::Resample(
            "prepared audio contains no frames".to_owned(),
        ));
    }

    Ok(PreparedAsset {
        audio: Arc::new(PreparedAudio::new(
            target_sample_rate,
            source_metadata,
            channels,
        )),
        source: Arc::new(std::sync::OnceLock::new()),
    })
}
pub(crate) fn load_audio(
    reference: &AssetReference,
    definition_base_dir: &Path,
) -> Result<DecodedAudioAsset, AssetError> {
    load_wav_with_channels(reference, definition_base_dir, &[1, 2])
}

fn load_wav_with_channels(
    reference: &AssetReference,
    definition_base_dir: &Path,
    allowed_channels: &[usize],
) -> Result<DecodedAudioAsset, AssetError> {
    let resolved_path = resolve_path(definition_base_dir, &reference.path);
    let bytes =
        std::fs::read(&resolved_path).map_err(|error| AssetError::NotFound(error.to_string()))?;
    let digest = Sha256::digest(&bytes);
    let mut actual_hash = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(actual_hash, "{byte:02x}");
    }
    if let Some(expected) = &reference.sha256 {
        if !expected.eq_ignore_ascii_case(&actual_hash) {
            return Err(AssetError::HashMismatch {
                expected: expected.clone(),
                actual: actual_hash,
            });
        }
    }

    let decoded = decode_wav(&resolved_path)?;
    if !allowed_channels.contains(&decoded.channels) {
        return Err(AssetError::Decode(format!(
            "WAV asset has {} channels; supported channel counts are {allowed_channels:?}",
            decoded.channels
        )));
    }
    let source_frames = decoded.samples.len() / decoded.channels;

    Ok(DecodedAudioAsset {
        sample_rate: decoded.sample_rate,
        channels: decoded.channels,
        bits_per_sample: decoded.bits_per_sample,
        source_frames,
        samples: decoded.samples,
    })
}

pub(crate) fn prepare_convolution_asset(
    reference: &AssetReference,
    definition_base_dir: &Path,
    target_sample_rate: f64,
) -> Result<PreparedConvolutionAsset, AssetError> {
    let decoded = load_wav_with_channels(reference, definition_base_dir, &[1, 2, 4])?;
    let source_metadata = SampleMetadata {
        source_sample_rate: decoded.sample_rate,
        source_channels: decoded.channels,
        bits_per_sample: decoded.bits_per_sample,
        source_frames: decoded.source_frames,
    };
    let mut planar = prepare_planar_channels(
        &decoded.samples,
        decoded.channels,
        f64::from(decoded.sample_rate),
        target_sample_rate,
    )?;
    let frames = planar.first().map_or(0, Vec::len);
    if frames == 0 || planar.iter().any(|channel| channel.len() != frames) {
        return Err(AssetError::Resample(
            "convolution channels have different prepared frame counts".to_owned(),
        ));
    }
    let channels = match planar.as_mut_slice() {
        [mono] => PreparedConvolutionChannels::Mono {
            samples: Arc::from(std::mem::take(mono)),
        },
        [left, right] => PreparedConvolutionChannels::Stereo {
            left: Arc::from(std::mem::take(left)),
            right: Arc::from(std::mem::take(right)),
        },
        [ll, lr, rl, rr] => PreparedConvolutionChannels::Quad {
            ll: Arc::from(std::mem::take(ll)),
            lr: Arc::from(std::mem::take(lr)),
            rl: Arc::from(std::mem::take(rl)),
            rr: Arc::from(std::mem::take(rr)),
        },
        _ => {
            return Err(AssetError::Decode(
                "convolution supports mono, stereo, and four-channel WAV assets".to_owned(),
            ));
        }
    };
    Ok(PreparedConvolutionAsset {
        sample_rate: target_sample_rate,
        frames,
        source_metadata,
        channels,
    })
}

pub(crate) fn load_mono_audio(
    reference: &AssetReference,
    definition_base_dir: &Path,
    channel_mode: MonoChannelMode,
) -> Result<MonoAudioAsset, AssetError> {
    let decoded = load_audio(reference, definition_base_dir)?;
    let (samples, phase_warning) = downmix(&decoded.samples, decoded.channels, channel_mode)
        .ok_or_else(|| AssetError::Decode("decoded WAV contains no frames".to_owned()))?;

    Ok(MonoAudioAsset {
        sample_rate: decoded.sample_rate,
        channels: decoded.channels,
        bits_per_sample: decoded.bits_per_sample,
        source_frames: decoded.source_frames,
        samples,
        phase_warning,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DecodedAudioAsset {
    pub(crate) sample_rate: u32,
    pub(crate) channels: usize,
    pub(crate) bits_per_sample: Option<u32>,
    pub(crate) source_frames: usize,
    pub(crate) samples: Vec<f32>,
}

fn prepare_channels(
    interleaved: &[f32],
    channels: usize,
    source_sample_rate: f64,
    target_sample_rate: f64,
) -> Result<PreparedAudioChannels, AssetError> {
    let mut planar = prepare_planar_channels(
        interleaved,
        channels,
        source_sample_rate,
        target_sample_rate,
    )?;
    match planar.as_mut_slice() {
        [mono] => Ok(PreparedAudioChannels::Mono {
            samples: Arc::from(std::mem::take(mono)),
        }),
        [left, right] => {
            if left.len() != right.len() {
                return Err(AssetError::Resample(
                    "stereo channels have different prepared frame counts".to_owned(),
                ));
            }
            Ok(PreparedAudioChannels::Stereo {
                left: Arc::from(std::mem::take(left)),
                right: Arc::from(std::mem::take(right)),
            })
        }
        _ => Err(AssetError::Decode(
            "only mono and stereo WAV assets are supported".to_owned(),
        )),
    }
}

fn prepare_planar_channels(
    interleaved: &[f32],
    channels: usize,
    source_sample_rate: f64,
    target_sample_rate: f64,
) -> Result<Vec<Vec<f32>>, AssetError> {
    let mut planar = (0..channels)
        .map(|channel| {
            interleaved
                .iter()
                .skip(channel)
                .step_by(channels)
                .copied()
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    if (source_sample_rate - target_sample_rate).abs() >= f64::EPSILON {
        planar = resample_planar(&planar, source_sample_rate, target_sample_rate)?;
    }
    for channel in &planar {
        if channel.is_empty() || !channel.iter().all(|sample| sample.is_finite()) {
            return Err(AssetError::Resample(
                "prepared audio contains a non-finite or empty channel".to_owned(),
            ));
        }
    }
    Ok(planar)
}

pub(crate) fn resolved_asset_path(base_dir: &Path, reference: &str) -> PathBuf {
    resolve_path(base_dir, reference)
}

fn resolve_path(base_dir: &Path, reference: &str) -> PathBuf {
    let path = Path::new(reference);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    };
    #[cfg(windows)]
    {
        std::fs::canonicalize(&resolved).unwrap_or(resolved)
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

struct DecodedAudio {
    sample_rate: u32,
    channels: usize,
    bits_per_sample: Option<u32>,
    samples: Vec<f32>,
}

struct WavSource {
    format: Box<dyn FormatReader>,
    track_id: u32,
    parameters: AudioCodecParameters,
    metadata: AudioFileMetadata,
}

#[allow(clippy::cast_precision_loss)]
fn open_wav(path: &Path) -> Result<WavSource, AssetError> {
    let source =
        std::fs::File::open(path).map_err(|error| AssetError::NotFound(error.to_string()))?;
    let stream = MediaSourceStream::new(
        Box::new(source),
        symphonia::core::io::MediaSourceStreamOptions::default(),
    );
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        hint.with_extension(extension);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| AssetError::Decode(error.to_string()))?;
    let (track_id, codec_params, frames) = {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| AssetError::Decode("WAV has no audio track".to_owned()))?;
        (
            track.id,
            track
                .codec_params
                .clone()
                .ok_or_else(|| AssetError::Decode("WAV codec parameters are missing".to_owned()))?,
            track.num_frames,
        )
    };
    let audio_params = codec_params
        .audio()
        .ok_or_else(|| AssetError::Decode("WAV codec parameters are not audio".to_owned()))?;
    let sample_rate = audio_params
        .sample_rate
        .ok_or_else(|| AssetError::Decode("WAV sample rate is missing".to_owned()))?;
    if sample_rate == 0 {
        return Err(AssetError::Decode(
            "WAV sample rate must be positive".to_owned(),
        ));
    }
    let channels = audio_params
        .channels
        .as_ref()
        .map(symphonia::core::audio::Channels::count)
        .ok_or_else(|| AssetError::Decode("WAV channel layout is missing".to_owned()))?;
    if channels == 0 {
        return Err(AssetError::Decode(
            "WAV must contain at least one channel".to_owned(),
        ));
    }
    if let Some(format) = audio_params.sample_format {
        let supported = matches!(
            format,
            SampleFormat::S16
                | SampleFormat::S24
                | SampleFormat::S32
                | SampleFormat::F32
                | SampleFormat::F64
        );
        if !supported {
            return Err(AssetError::Decode(format!(
                "unsupported WAV sample format {format:?}"
            )));
        }
    }
    let bits_per_sample = audio_params.bits_per_sample.or(match audio_params.codec {
        CODEC_ID_PCM_F32LE | CODEC_ID_PCM_F32BE => Some(32),
        CODEC_ID_PCM_F64LE | CODEC_ID_PCM_F64BE => Some(64),
        _ => None,
    });
    if let Some(bits) = bits_per_sample {
        if !matches!(bits, 16 | 24 | 32 | 64) {
            return Err(AssetError::Decode(format!(
                "unsupported WAV bit depth {bits}"
            )));
        }
    }

    Ok(WavSource {
        format,
        track_id,
        parameters: audio_params.clone(),
        metadata: AudioFileMetadata {
            sample_rate,
            channels,
            bits_per_sample,
            frames,
            duration_seconds: frames.map(|frames| frames as f64 / f64::from(sample_rate)),
        },
    })
}

fn decode_wav(path: &Path) -> Result<DecodedAudio, AssetError> {
    let WavSource {
        mut format,
        track_id,
        parameters,
        metadata,
    } = open_wav(path)?;
    let audio_params = &parameters;
    let sample_rate = metadata.sample_rate;
    let channels = metadata.channels;
    let mut codec_decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_params, &AudioDecoderOptions::default())
        .map_err(|error| AssetError::Decode(error.to_string()))?;
    let mut samples = Vec::<f32>::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => {
                return Err(AssetError::Decode(
                    "WAV decoder requested a reset".to_owned(),
                ));
            }
            Err(error) => return Err(AssetError::Decode(error.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        let packet_samples = codec_decoder
            .decode(&packet)
            .map_err(|error| AssetError::Decode(error.to_string()))?;
        let mut packet_samples_f32 = Vec::new();
        packet_samples.copy_to_vec_interleaved(&mut packet_samples_f32);
        samples.extend_from_slice(&packet_samples_f32);
    }
    let source_frames = samples
        .len()
        .checked_div(channels)
        .filter(|frames| *frames > 0)
        .ok_or_else(|| AssetError::Decode("decoded WAV contains no frames".to_owned()))?;
    if samples.len() != source_frames * channels {
        return Err(AssetError::Decode(
            "decoded WAV has an incomplete final frame".to_owned(),
        ));
    }
    if !samples.iter().all(|sample| sample.is_finite()) {
        return Err(AssetError::Decode(
            "decoded WAV contains a non-finite sample".to_owned(),
        ));
    }
    Ok(DecodedAudio {
        sample_rate,
        channels,
        bits_per_sample: metadata.bits_per_sample,
        samples,
    })
}

fn downmix(
    samples: &[f32],
    channels: usize,
    mode: MonoChannelMode,
) -> Option<(Vec<f32>, Option<DownmixPhaseWarning>)> {
    if channels == 0 || samples.is_empty() || samples.len() % channels != 0 {
        return None;
    }
    if channels == 1 {
        return Some((samples.to_vec(), None));
    }
    if channels != 2 {
        return None;
    }
    match mode {
        MonoChannelMode::Left => Some((
            samples
                .chunks_exact(2)
                .map(|frame| frame[0])
                .collect::<Vec<_>>(),
            None,
        )),
        MonoChannelMode::Right => Some((
            samples
                .chunks_exact(2)
                .map(|frame| frame[1])
                .collect::<Vec<_>>(),
            None,
        )),
        MonoChannelMode::Mid => {
            let mono = samples
                .chunks_exact(2)
                .map(|frame| f32::midpoint(frame[0], frame[1]))
                .collect::<Vec<_>>();
            let correlation = zero_mean_correlation(samples.len() / 2, |index| {
                let frame = index * 2;
                (samples[frame], samples[frame + 1])
            })?;
            let phase_warning = (correlation < DOWNMIX_PHASE_CORRELATION_WARNING_THRESHOLD)
                .then_some(DownmixPhaseWarning { correlation });
            Some((mono, phase_warning))
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn resample_planar(
    planar: &[Vec<f32>],
    source_sample_rate: f64,
    target_sample_rate: f64,
) -> Result<Vec<Vec<f32>>, AssetError> {
    if planar.is_empty() {
        return Err(AssetError::Resample(
            "resampling requires at least one channel".to_owned(),
        ));
    }
    let source_frames = planar[0].len();
    if source_frames == 0 || planar.iter().any(|channel| channel.len() != source_frames) {
        return Err(AssetError::Resample(
            "resampling requires equal non-empty channel lengths".to_owned(),
        ));
    }
    if source_frames < 4 {
        return Ok(planar
            .iter()
            .map(|channel| linear_resample(channel, source_sample_rate, target_sample_rate))
            .collect());
    }
    let channels = planar.len();
    let ratio = target_sample_rate / source_sample_rate;
    let expected_len = ((source_frames as f64 * ratio).round() as usize).max(1);
    let parameters = SincInterpolationParameters::new(256, WindowFunction::BlackmanHarris2)
        .f_cutoff(0.95)
        .oversampling_factor(256)
        .interpolation(SincInterpolationType::Cubic);
    let pre_pad = parameters.sinc_len;
    let post_pad = parameters.sinc_len * 2;
    let padded_len = pre_pad + source_frames + post_pad;
    let padded = planar
        .iter()
        .map(|channel| {
            let mut padded = Vec::with_capacity(padded_len);
            padded.resize(pre_pad, channel[0]);
            padded.extend_from_slice(channel);
            padded.resize(
                padded_len,
                *channel.last().expect("source frames is positive"),
            );
            padded
        })
        .collect::<Vec<_>>();
    let mut resampler = Async::<f32>::new_sinc(
        ratio,
        1.0,
        &parameters,
        padded_len,
        channels,
        FixedAsync::Input,
    )
    .map_err(|error| AssetError::Resample(error.to_string()))?;
    let input = SequentialSliceOfVecs::new(&padded, channels, padded_len)
        .map_err(|error| AssetError::Resample(error.to_string()))?;
    let interleaved = resampler
        .process_all(&input, padded_len, None)
        .map_err(|error| AssetError::Resample(error.to_string()))?
        .take_data();
    let available_frames = interleaved.len() / channels;
    let trim_start = resampler.output_delay() + ((pre_pad as f64) * ratio).round() as usize;
    let trim_end = trim_start + expected_len;
    if trim_end > available_frames {
        return Err(AssetError::Resample(format!(
            "resampled audio contains {available_frames} frames but {trim_end} are required"
        )));
    }
    let output_channels = (0..channels)
        .map(|channel| {
            (trim_start..trim_end)
                .map(|frame| interleaved[frame * channels + channel])
                .collect::<Vec<_>>()
        })
        .collect();
    Ok(output_channels)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn linear_resample(samples: &[f32], source_sample_rate: f64, target_sample_rate: f64) -> Vec<f32> {
    let output_len =
        ((samples.len() as f64 * target_sample_rate / source_sample_rate).round() as usize).max(1);
    (0..output_len)
        .map(|index| {
            let position = index as f64 * source_sample_rate / target_sample_rate;
            let left = position.floor() as usize;
            let left = left.min(samples.len() - 1);
            let right = (left + 1).min(samples.len() - 1);
            let fraction = position.fract() as f32;
            samples[left] + fraction * (samples[right] - samples[left])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        AssetError, AudioChannel, MipReadRegion, PreparedAudio, PreparedAudioChannels,
        PreparedAudioMipmaps, PreparedConvolutionChannels, SampleMetadata, downmix,
        measure_audio_region, prepare_asset, prepare_convolution_asset, resample_planar,
    };
    #[cfg(windows)]
    use super::{load_audio, resolve_path};
    use crate::definition::{AssetReference, MonoChannelMode, SampleNormalizationMeasure};
    use crate::runtime::dsp::{db_to_linear, level_to_db};
    use crate::runtime::interpolation::cubic_interpolate;

    fn write_pcm16_wav(path: &Path, channels: u16, sample_rate: u32, samples: &[i16]) {
        let payload_len = u32::try_from(samples.len() * 2).expect("test WAV fits RIFF");
        let block_align = channels * 2;
        let byte_rate = sample_rate * u32::from(block_align);
        let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("test WAV writes");
    }

    fn write_pcm24_wav(path: &Path, channels: u16, sample_rate: u32, samples: &[i32]) {
        let payload_len = u32::try_from(samples.len() * 3).expect("test WAV fits RIFF");
        let block_align = channels * 3;
        let byte_rate = sample_rate * u32::from(block_align);
        let mut bytes = Vec::with_capacity(44 + samples.len() * 3);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&24_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes()[..3]);
        }
        std::fs::write(path, bytes).expect("test WAV writes");
    }

    fn write_pcm32_wav(path: &Path, channels: u16, sample_rate: u32, samples: &[i32]) {
        let payload_len = u32::try_from(samples.len() * 4).expect("test WAV fits RIFF");
        let block_align = channels * 4;
        let byte_rate = sample_rate * u32::from(block_align);
        let mut bytes = Vec::with_capacity(44 + samples.len() * 4);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&32_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("test WAV writes");
    }

    fn write_float32_wav(path: &Path, channels: u16, sample_rate: u32, samples: &[f32]) {
        let payload_len = u32::try_from(samples.len() * 4).expect("test WAV fits RIFF");
        let block_align = channels * 4;
        let byte_rate = sample_rate * u32::from(block_align);
        let mut bytes = Vec::with_capacity(44 + samples.len() * 4);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&32_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("test WAV writes");
    }

    fn write_float64_wav(path: &Path, channels: u16, sample_rate: u32, samples: &[f64]) {
        let payload_len = u32::try_from(samples.len() * 8).expect("test WAV fits RIFF");
        let block_align = channels * 8;
        let byte_rate = sample_rate * u32::from(block_align);
        let mut bytes = Vec::with_capacity(44 + samples.len() * 8);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + payload_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&64_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("test WAV writes");
    }

    fn fixture_directory() -> tempfile::TempDir {
        tempfile::tempdir().expect("fixture directory creates")
    }

    fn reference_for(path: &Path) -> AssetReference {
        AssetReference {
            path: path.to_string_lossy().into_owned(),
            sha256: None,
        }
    }

    fn mono_audio(sample_rate: f64, samples: Vec<f32>) -> PreparedAudio {
        let frames = samples.len();
        PreparedAudio::new(
            sample_rate,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(32),
                source_frames: frames,
            },
            PreparedAudioChannels::Mono {
                samples: std::sync::Arc::from(samples),
            },
        )
    }

    fn stereo_audio(sample_rate: f64, left: Vec<f32>, right: Vec<f32>) -> PreparedAudio {
        let frames = left.len();
        PreparedAudio::new(
            sample_rate,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 2,
                bits_per_sample: Some(32),
                source_frames: frames,
            },
            PreparedAudioChannels::Stereo {
                left: std::sync::Arc::from(left),
                right: std::sync::Arc::from(right),
            },
        )
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn sine(frames: usize, frequency: f64, amplitude: f32, sample_rate: f64) -> Vec<f32> {
        (0..frames)
            .map(|frame| {
                let phase = std::f64::consts::TAU * frequency * frame as f64 / sample_rate;
                amplitude * phase.sin() as f32
            })
            .collect()
    }

    #[allow(clippy::cast_precision_loss)]
    fn amplitude_at(samples: &[f32], sample_rate: f64, frequency: f64) -> f64 {
        let count = samples.len();
        let mut real = 0.0_f64;
        let mut imaginary = 0.0_f64;
        for (index, sample) in samples.iter().enumerate() {
            let time = index as f64;
            let window = 0.5 - 0.5 * (std::f64::consts::TAU * time / (count - 1) as f64).cos();
            let angle = std::f64::consts::TAU * frequency * time / sample_rate;
            real += f64::from(*sample) * window * angle.cos();
            imaginary -= f64::from(*sample) * window * angle.sin();
        }
        let scale = 4.0 / count as f64;
        scale * real.hypot(imaginary)
    }

    #[allow(clippy::cast_precision_loss)]
    fn composite() -> PreparedAudio {
        const FRAMES: usize = 48_000;
        let samples = (0..FRAMES)
            .map(|index| {
                let time = index as f32 / 48_000.0;
                (std::f32::consts::TAU * 1_000.0 * time).sin() * 0.4
                    + (std::f32::consts::TAU * 4_000.0 * time).sin() * 0.4
            })
            .collect::<Vec<_>>();
        PreparedAudio::new(
            48_000.0,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(32),
                source_frames: FRAMES,
            },
            PreparedAudioChannels::Mono {
                samples: std::sync::Arc::from(samples),
            },
        )
    }

    #[test]
    fn octave_mipmaps_suppress_aliasing_at_eight_times_playback() {
        let audio = composite();
        let mipmaps = PreparedAudioMipmaps::new(&audio);
        let rendered = (0..8_192)
            .map(|index| {
                mipmaps.sample_bandlimited(
                    &audio,
                    AudioChannel::Left,
                    f64::from(index) * 8.0,
                    8.0,
                    MipReadRegion::new(0, audio.frames, false),
                )
            })
            .collect::<Vec<_>>();
        let signal = amplitude_at(&rendered, 48_000.0, 8_000.0);
        let alias = amplitude_at(&rendered, 48_000.0, 16_000.0);
        #[allow(clippy::cast_possible_truncation)]
        let ratio_db = level_to_db((alias / signal) as f32);
        assert!(signal > 0.0);
        assert!(ratio_db < -65.0, "alias ratio is {ratio_db} dB");
    }

    #[test]
    fn unity_playback_reproduces_the_source_amplitudes() {
        let audio = composite();
        let mipmaps = PreparedAudioMipmaps::new(&audio);
        let rendered = (0..8_192)
            .map(|index| {
                mipmaps.sample_bandlimited(
                    &audio,
                    AudioChannel::Left,
                    f64::from(index),
                    1.0,
                    MipReadRegion::new(0, audio.frames, false),
                )
            })
            .collect::<Vec<_>>();
        for frequency in [1_000.0, 4_000.0] {
            let measured = amplitude_at(&rendered, 48_000.0, frequency);
            let error = (measured - 0.4).abs() / 0.4;
            assert!(error < 0.01, "{frequency} Hz error is {error}");
        }
    }

    #[test]
    fn region_bounds_keep_mipmap_interpolation_inside_the_region() {
        let mut samples = vec![1_000.0; 4_096];
        samples[1_000..2_000].fill(0.25);
        let audio = PreparedAudio::new(
            48_000.0,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(32),
                source_frames: samples.len(),
            },
            PreparedAudioChannels::Mono {
                samples: std::sync::Arc::from(samples),
            },
        );
        let mipmaps = PreparedAudioMipmaps::new(&audio);
        let value = mipmaps.sample_bandlimited(
            &audio,
            AudioChannel::Left,
            1_000.0,
            1.0,
            MipReadRegion::new(1_000, 2_000, false),
        );
        assert!((value - 0.25).abs() < 1.0e-6);
    }

    #[test]
    fn loop_wrap_reads_interpolation_neighbors_from_the_loop_head() {
        let samples = [0.0_f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let audio = PreparedAudio::new(
            48_000.0,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(32),
                source_frames: samples.len(),
            },
            PreparedAudioChannels::Mono {
                samples: std::sync::Arc::from(samples),
            },
        );
        let mipmaps = PreparedAudioMipmaps::new(&audio);
        let value = mipmaps.sample_bandlimited(
            &audio,
            AudioChannel::Left,
            4.5,
            1.0,
            MipReadRegion::new(2, 5, true),
        );
        let expected = cubic_interpolate(samples[3], samples[4], samples[2], samples[3], 0.5);
        assert!((value - expected).abs() < 1.0e-6);
    }

    #[test]
    fn prepare_asset_decodes_pcm32_and_float64_and_rejects_f64_overflow() {
        let directory = fixture_directory();
        let pcm32_path = directory.path().join("pcm32.wav");
        write_pcm32_wav(
            &pcm32_path,
            1,
            48_000,
            &[0x2000_0000, -0x2000_0000, 0x1000_0000],
        );
        let pcm32 = prepare_asset(&reference_for(&pcm32_path), Path::new("."), 48_000.0)
            .expect("32-bit PCM prepares");
        assert_eq!(pcm32.audio.source_metadata.bits_per_sample, Some(32));
        let PreparedAudioChannels::Mono { samples } = &pcm32.audio.channels else {
            panic!("mono asset prepares as mono");
        };
        for (actual, expected) in samples.iter().zip([0.25_f32, -0.25, 0.125]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }

        let float_path = directory.path().join("float64.wav");
        write_float64_wav(&float_path, 1, 48_000, &[0.25, -0.5, 0.75]);
        let float = prepare_asset(&reference_for(&float_path), Path::new("."), 48_000.0)
            .expect("64-bit float prepares");
        assert_eq!(float.audio.source_metadata.bits_per_sample, Some(64));
        let PreparedAudioChannels::Mono { samples } = &float.audio.channels else {
            panic!("mono asset prepares as mono");
        };
        for (actual, expected) in samples.iter().zip([0.25_f32, -0.5, 0.75]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }

        let overflow_path = directory.path().join("overflow.wav");
        write_float64_wav(&overflow_path, 1, 48_000, &[1.0e300, 0.0, 0.0]);
        let error = prepare_asset(&reference_for(&overflow_path), Path::new("."), 48_000.0)
            .expect_err("f64 overflow must fail");
        assert!(matches!(error, AssetError::Decode(_)));
    }

    #[test]
    fn sinc_resample_preserves_leading_edge_and_group_delay_alignment() {
        let constant = resample_planar(&[vec![0.25; 4_410]], 44_100.0, 48_000.0)
            .expect("constant resample succeeds");
        let mut impulse = vec![0.0_f32; 4_410];
        impulse[2_205] = 1.0;
        let impulse =
            resample_planar(&[impulse], 44_100.0, 48_000.0).expect("impulse resample succeeds");

        assert_eq!(constant[0].len(), 4_800);
        assert!(
            constant[0]
                .iter()
                .all(|sample| (sample - 0.25).abs() < 1.0e-4)
        );
        assert_eq!(impulse[0].len(), 4_800);
        let peak = impulse[0]
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
            .map(|(index, _)| index)
            .expect("impulse output is non-empty");
        assert!(peak.abs_diff(2_400) <= 1, "impulse peak was {peak}");
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn sinc_resample_attenuates_stopband_aliasing_below_80db() {
        let source = sine(19_200, 36_000.0, 0.8, 96_000.0);
        let input_rms = (source
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum::<f64>()
            / source.len() as f64)
            .sqrt();
        let output =
            resample_planar(&[source], 96_000.0, 48_000.0).expect("stopband resample succeeds");

        assert_eq!(output[0].len(), 9_600);
        // Exclude the sinc transition at both edges so the measurement covers the stopband.
        let middle = &output[0][512..9_088];
        let middle_rms = (middle
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum::<f64>()
            / middle.len() as f64)
            .sqrt();
        assert!(
            middle_rms / input_rms < 1.0e-4,
            "ratio was {}",
            middle_rms / input_rms
        );
    }

    #[test]
    fn sinc_resample_planar_processes_stereo_channels_independently() {
        let left = sine(8_820, 440.0, 0.5, 44_100.0);
        let right = sine(8_820, 880.0, 0.5, 44_100.0);
        let output =
            resample_planar(&[left, right], 44_100.0, 48_000.0).expect("stereo resample succeeds");

        assert_eq!(output[0].len(), 9_600);
        assert_eq!(output[1].len(), 9_600);
        let left_own = amplitude_at(&output[0], 48_000.0, 440.0);
        let left_cross = amplitude_at(&output[0], 48_000.0, 880.0);
        let right_own = amplitude_at(&output[1], 48_000.0, 880.0);
        let right_cross = amplitude_at(&output[1], 48_000.0, 440.0);
        assert!(left_own > right_cross * 1.0e3);
        assert!(right_own > left_cross * 1.0e3);
        assert!(left_own > 0.4);
        assert!(right_own > 0.4);
    }

    #[test]
    fn downmix_supports_left_right_mid_and_warns_on_negative_phase_correlation() {
        let left = sine(1_024, 440.0, 0.5, 48_000.0);
        let interleaved = left
            .iter()
            .flat_map(|sample| [*sample, -*sample])
            .collect::<Vec<_>>();

        let (left_only, left_warning) =
            downmix(&interleaved, 2, MonoChannelMode::Left).expect("left downmix");
        let (right_only, right_warning) =
            downmix(&interleaved, 2, MonoChannelMode::Right).expect("right downmix");
        let (mid, mid_warning) =
            downmix(&interleaved, 2, MonoChannelMode::Mid).expect("mid downmix");

        assert_eq!(left_only, left);
        assert!(
            left_only
                .iter()
                .zip(&right_only)
                .all(|(left, right)| (*left + *right).abs() < f32::EPSILON)
        );
        assert_eq!(left_warning, None);
        assert_eq!(right_warning, None);
        assert!(mid.iter().all(|sample| *sample == 0.0));
        let warning = mid_warning.expect("negative correlation warns");
        assert!(warning.correlation < -0.99);
    }

    #[test]
    fn rms_active_uses_two_stage_block_gating_immune_to_spikes_and_noise_floor() {
        let mut spiked = sine(48_000, 440.0, 0.5, 48_000.0);
        spiked[12_345] = 1.0;
        let spiked = stereo_audio(48_000.0, spiked.clone(), spiked);
        let mut half_silent = sine(48_000, 440.0, 0.5, 48_000.0);
        half_silent[24_000..].fill(0.0);
        let half_silent = mono_audio(48_000.0, half_silent);
        let quiet = mono_audio(48_000.0, sine(48_000, 440.0, db_to_linear(-85.0), 48_000.0));

        let spiked_rms =
            measure_audio_region(&spiked, 0, 48_000, SampleNormalizationMeasure::RmsActive)
                .expect("spiked signal measures");
        let half_silent_rms = measure_audio_region(
            &half_silent,
            0,
            48_000,
            SampleNormalizationMeasure::RmsActive,
        )
        .expect("half silent signal measures");
        let quiet_rms =
            measure_audio_region(&quiet, 0, 48_000, SampleNormalizationMeasure::RmsActive);
        let peak = measure_audio_region(&spiked, 0, 48_000, SampleNormalizationMeasure::Peak);

        assert!((spiked_rms - 0.5 / 2.0_f64.sqrt()).abs() < 0.01);
        assert!((half_silent_rms - 0.5 / 2.0_f64.sqrt()).abs() < 0.01);
        assert_eq!(quiet_rms, None);
        assert_eq!(peak, Some(1.0));
    }

    #[test]
    fn prepare_asset_decodes_pcm24_and_float32() {
        let directory = fixture_directory();
        let pcm24_path = directory.path().join("pcm24.wav");
        write_pcm24_wav(&pcm24_path, 1, 48_000, &[0x0012_3456, -0x0012_3456, 0]);
        let pcm24 = prepare_asset(&reference_for(&pcm24_path), Path::new("."), 48_000.0)
            .expect("24-bit PCM asset prepares");
        assert_eq!(pcm24.audio.source_metadata.bits_per_sample, Some(24));
        assert_eq!(pcm24.audio.source_metadata.source_frames, 3);
        assert!(matches!(
            &pcm24.audio.channels,
            PreparedAudioChannels::Mono { .. }
        ));

        let float32_path = directory.path().join("float32.wav");
        write_float32_wav(&float32_path, 1, 48_000, &[0.25, -0.5, 0.75]);
        let float32 = prepare_asset(&reference_for(&float32_path), Path::new("."), 48_000.0)
            .expect("32-bit float asset prepares");
        assert_eq!(float32.audio.source_metadata.source_frames, 3);
        assert!(matches!(
            &float32.audio.channels,
            PreparedAudioChannels::Mono { .. }
        ));
    }

    #[test]
    fn prepare_asset_resamples_96khz_to_the_engine_rate() {
        let directory = fixture_directory();
        let path = directory.path().join("96khz.wav");
        let samples = (0..960)
            .map(|index| if index % 2 == 0 { 16_384 } else { -16_384 })
            .collect::<Vec<_>>();
        write_pcm16_wav(&path, 1, 96_000, &samples);
        let result = prepare_asset(&reference_for(&path), Path::new("."), 48_000.0)
            .expect("96 kHz asset prepares");
        assert_eq!(result.audio.source_metadata.source_sample_rate, 96_000);
        assert_eq!(result.audio.frames, 480);
        if let PreparedAudioChannels::Mono { samples } = &result.audio.channels {
            assert!(samples.iter().all(|sample| sample.is_finite()));
        }
    }

    #[test]
    fn prepare_asset_rejects_more_than_two_channels() {
        let directory = fixture_directory();
        let path = directory.path().join("three-channel.wav");
        write_pcm16_wav(&path, 3, 48_000, &[0, 1, 2, 3, 4, 5]);
        let error = prepare_asset(&reference_for(&path), Path::new("."), 48_000.0)
            .expect_err("three-channel asset must fail");
        assert!(matches!(error, AssetError::Decode(_)));
    }

    #[test]
    fn prepare_asset_rejects_non_finite_float_samples() {
        let directory = fixture_directory();
        let path = directory.path().join("nan.wav");
        write_float32_wav(&path, 1, 48_000, &[0.0, f32::NAN, 0.0]);
        let error = prepare_asset(&reference_for(&path), Path::new("."), 48_000.0)
            .expect_err("non-finite sample must fail");
        assert!(matches!(error, AssetError::Decode(_)));
    }

    #[test]
    fn prepare_asset_rejects_a_hash_mismatch() {
        let directory = fixture_directory();
        let path = directory.path().join("hash.wav");
        write_pcm16_wav(&path, 1, 48_000, &[0, 1, -1, 0]);
        let reference = AssetReference {
            path: path.to_string_lossy().into_owned(),
            sha256: Some("00".repeat(32)),
        };
        let error =
            prepare_asset(&reference, Path::new("."), 48_000.0).expect_err("wrong hash must fail");
        assert!(matches!(error, AssetError::HashMismatch { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn long_windows_sample_paths_load_from_relative_and_extended_forms() {
        let directory = fixture_directory();
        let canonical_root = std::fs::canonicalize(directory.path()).expect("temp path resolves");
        let root_text = canonical_root.to_string_lossy();
        let root_without_prefix = Path::new(
            root_text
                .strip_prefix(r"\\?\")
                .expect("canonical Windows path has the extended prefix"),
        )
        .to_path_buf();
        let mut relative = std::path::PathBuf::new();
        for index in 0..7 {
            relative.push(format!("segment-{index}-{}", "x".repeat(32)));
        }
        let filename = relative.join("long-sample.wav");
        let extended_path = canonical_root.join(&filename);
        std::fs::create_dir_all(extended_path.parent().expect("file parent exists"))
            .expect("long path directories create");
        write_pcm16_wav(&extended_path, 1, 48_000, &[16_384, -16_384, 8_192, -8_192]);
        let unprefixed_path = root_without_prefix.join(&filename);
        assert!(unprefixed_path.to_string_lossy().len() > 260);

        let relative_audio = load_audio(
            &AssetReference {
                path: filename.to_string_lossy().into_owned(),
                sha256: None,
            },
            &root_without_prefix,
        )
        .expect("long relative path loads");
        let extended_audio = load_audio(
            &AssetReference {
                path: extended_path.to_string_lossy().into_owned(),
                sha256: None,
            },
            Path::new("."),
        )
        .expect("extended path loads");
        assert_eq!(relative_audio.samples, extended_audio.samples);
        assert!(
            resolve_path(Path::new("."), &extended_path.to_string_lossy())
                .to_string_lossy()
                .starts_with(r"\\?\")
        );
    }

    #[test]
    fn convolution_asset_reads_four_channels_and_rejects_three() {
        let directory = fixture_directory();
        let quad_path = directory.path().join("quad.wav");
        write_float32_wav(
            &quad_path,
            4,
            48_000,
            &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8],
        );
        let prepared =
            prepare_convolution_asset(&reference_for(&quad_path), Path::new("."), 48_000.0)
                .expect("four-channel convolution asset prepares");
        let PreparedConvolutionChannels::Quad { ll, lr, rl, rr } = &prepared.channels else {
            panic!("four-channel asset prepares as quad");
        };
        for (actual, expected) in ll.iter().zip([0.1_f32, 0.5]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }
        for (actual, expected) in lr.iter().zip([0.2_f32, 0.6]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }
        for (actual, expected) in rl.iter().zip([0.3_f32, 0.7]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }
        for (actual, expected) in rr.iter().zip([0.4_f32, 0.8]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }

        let three_path = directory.path().join("three.wav");
        write_float32_wav(&three_path, 3, 48_000, &[0.1, 0.2, 0.3]);
        assert!(matches!(
            prepare_convolution_asset(&reference_for(&three_path), Path::new("."), 48_000.0),
            Err(AssetError::Decode(_))
        ));
    }
}
