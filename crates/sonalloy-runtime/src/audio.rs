//! In-memory prepared audio shared by runtime generators and processors.

use std::ops::Range;
use std::sync::Arc;

use crate::dsp::octave_band_blend;
use crate::interpolation::cubic_interpolate;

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
pub enum PreparedConvolutionChannels {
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
pub struct PreparedConvolutionAsset {
    /// Sample rate of the prepared response.
    pub sample_rate: f64,
    /// Number of prepared frames in every response channel.
    pub frames: usize,
    /// Metadata from the source asset.
    pub source_metadata: SampleMetadata,
    /// Mono, stereo, or true-stereo response channels.
    pub channels: PreparedConvolutionChannels,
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
pub struct PreparedAudioMipmaps {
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
    /// Pair prepared audio with its octave mipmap pyramid.
    #[must_use]
    pub fn new(audio: Arc<PreparedAudio>, mipmaps: Arc<PreparedAudioMipmaps>) -> Self {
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
    #[must_use]
    pub fn frame_count(&self) -> usize {
        match self {
            Self::Mono { samples } => samples.len(),
            Self::Stereo { left, .. } => left.len(),
        }
    }
}

impl PreparedAudioMipmaps {
    /// Build the octave pyramid for one prepared source.
    #[must_use]
    pub fn new(audio: &PreparedAudio) -> Self {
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
        octave_band_blend(safe_level, distance)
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

#[cfg(test)]
mod tests {
    use super::{
        AudioChannel, MipReadRegion, PreparedAudio, PreparedAudioChannels, PreparedAudioMipmaps,
        SampleMetadata,
    };
    use crate::dsp::level_to_db;
    use crate::interpolation::cubic_interpolate;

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
}
