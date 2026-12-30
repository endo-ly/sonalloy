use realfft::{RealFftPlanner, num_complex::Complex};

use crate::audio::{PreparedConvolutionAsset, PreparedConvolutionChannels};

pub(crate) const CONVOLUTION_DIRECT_TAPS: usize = 64;
pub const CONVOLUTION_LATENCY_FRAMES: usize = 0;
pub(crate) const MAX_IR_SECONDS: f64 = 10.0;
pub(crate) const CONVOLUTION_BLOCK_SIZES: [usize; 4] = [64, 256, 1_024, 4_096];
pub(crate) const CONVOLUTION_IR_OFFSETS: [usize; 4] = [64, 256, 2_048, 16_384];
pub(crate) const CONVOLUTION_MAX_PARTITIONS: [usize; 4] = [3, 7, 14, usize::MAX];

/// Time-domain direct-form response for the first convolution stage.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PreparedConvolutionDirect {
    /// One response shared by both output channels.
    Mono(Box<[f32; CONVOLUTION_DIRECT_TAPS]>),
    /// Independent left and right responses.
    Stereo {
        left: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
        right: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
    },
    /// True-stereo LL, LR, RL, and RR responses.
    TrueStereo {
        ll: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
        lr: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
        rl: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
        rr: Box<[f32; CONVOLUTION_DIRECT_TAPS]>,
    },
}

/// Frequency-domain response of one Gardner stage.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PreparedConvolutionStageSpectra {
    /// One response shared by both output channels.
    Mono(Box<[Box<[Complex<f32>]>]>),
    /// Independent left and right responses.
    Stereo {
        left: Box<[Box<[Complex<f32>]>]>,
        right: Box<[Box<[Complex<f32>]>]>,
    },
    /// True-stereo LL, LR, RL, and RR responses.
    TrueStereo {
        ll: Box<[Box<[Complex<f32>]>]>,
        lr: Box<[Box<[Complex<f32>]>]>,
        rl: Box<[Box<[Complex<f32>]>]>,
        rr: Box<[Box<[Complex<f32>]>]>,
    },
}

/// One non-uniform FFT partition stage.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedConvolutionStage {
    pub(crate) block_size: usize,
    pub(crate) fft_size: usize,
    pub(crate) ir_offset: usize,
    pub(crate) spectra: PreparedConvolutionStageSpectra,
}

impl PreparedConvolutionStage {
    /// Return the total number of prepared FFT partitions.
    #[must_use]
    pub(crate) fn partition_count(&self) -> usize {
        match &self.spectra {
            PreparedConvolutionStageSpectra::Mono(partitions) => partitions.len(),
            PreparedConvolutionStageSpectra::Stereo { left, .. } => left.len(),
            PreparedConvolutionStageSpectra::TrueStereo { ll, .. } => ll.len(),
        }
    }
}

/// Immutable, non-uniformly partitioned impulse response.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedConvolutionIr {
    pub(crate) sample_rate: f64,
    pub(crate) source_channels: usize,
    pub(crate) source_frames: usize,
    pub(crate) prepared_frames: usize,
    pub(crate) direct: PreparedConvolutionDirect,
    pub(crate) stages: Box<[PreparedConvolutionStage]>,
}

impl PreparedConvolutionIr {
    /// Construct an empty impulse response at one sample rate.
    #[must_use]
    pub fn empty(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            source_channels: 1,
            source_frames: 0,
            prepared_frames: 0,
            direct: PreparedConvolutionDirect::Mono(Box::new([0.0; CONVOLUTION_DIRECT_TAPS])),
            stages: Box::new([]),
        }
    }

    pub(crate) fn partition_count(&self) -> usize {
        self.stages
            .iter()
            .map(PreparedConvolutionStage::partition_count)
            .sum()
    }
}

/// Prepare one decoded and resampled impulse response for zero-latency convolution.
///
/// # Errors
///
/// Returns an error when the response is invalid or cannot be partitioned.
pub fn prepare_convolution_ir(
    asset: &PreparedConvolutionAsset,
) -> Result<PreparedConvolutionIr, String> {
    if !asset.sample_rate.is_finite() || asset.sample_rate <= 0.0 {
        return Err("convolution sample rate must be finite and positive".to_owned());
    }
    if asset.frames == 0 {
        return Err("convolution impulse response must not be empty".to_owned());
    }
    let maximum_frames = (asset.sample_rate * MAX_IR_SECONDS).ceil();
    #[allow(clippy::cast_precision_loss)]
    if (asset.frames as f64) > maximum_frames {
        return Err(format!(
            "convolution impulse response must be at most {MAX_IR_SECONDS} seconds"
        ));
    }
    let components = Components::from_channels(&asset.channels)?;
    if components
        .slices()
        .iter()
        .any(|samples| samples.iter().any(|sample| !sample.is_finite()))
    {
        return Err("convolution impulse response contains a non-finite sample".to_owned());
    }
    let peak = components
        .slices()
        .iter()
        .flat_map(|samples| samples.iter())
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    if peak <= f32::EPSILON {
        return Err("convolution impulse response must contain a signal".to_owned());
    }

    let direct = components.direct();
    let mut planner = RealFftPlanner::<f32>::new();
    let mut stages = Vec::with_capacity(CONVOLUTION_BLOCK_SIZES.len());
    for (index, block_size) in CONVOLUTION_BLOCK_SIZES.into_iter().enumerate() {
        let fft_size = block_size * 2;
        let fft = planner.plan_fft_forward(fft_size);
        let offset = CONVOLUTION_IR_OFFSETS[index];
        let maximum_partitions = CONVOLUTION_MAX_PARTITIONS[index];
        let spectra = components.stage(&*fft, offset, block_size, maximum_partitions);
        stages.push(PreparedConvolutionStage {
            block_size,
            fft_size,
            ir_offset: offset,
            spectra,
        });
    }
    Ok(PreparedConvolutionIr {
        sample_rate: asset.sample_rate,
        source_channels: asset.source_metadata.source_channels,
        source_frames: asset.source_metadata.source_frames,
        prepared_frames: asset.frames,
        direct,
        stages: stages.into_boxed_slice(),
    })
}

enum Components<'a> {
    Mono(&'a [f32]),
    Stereo(&'a [f32], &'a [f32]),
    Quad(&'a [f32], &'a [f32], &'a [f32], &'a [f32]),
}

impl<'a> Components<'a> {
    fn from_channels(channels: &'a PreparedConvolutionChannels) -> Result<Self, String> {
        match channels {
            PreparedConvolutionChannels::Mono { samples } => Ok(Self::Mono(samples)),
            PreparedConvolutionChannels::Stereo { left, right } => {
                if left.len() != right.len() {
                    return Err(
                        "convolution stereo channels have different frame counts".to_owned()
                    );
                }
                Ok(Self::Stereo(left, right))
            }
            PreparedConvolutionChannels::Quad { ll, lr, rl, rr } => {
                if !(ll.len() == lr.len() && lr.len() == rl.len() && rl.len() == rr.len()) {
                    return Err(
                        "convolution four-channel responses have different frame counts".to_owned(),
                    );
                }
                Ok(Self::Quad(ll, lr, rl, rr))
            }
        }
    }

    fn slices(&self) -> Vec<&'a [f32]> {
        match self {
            Self::Mono(samples) => vec![samples],
            Self::Stereo(left, right) => vec![left, right],
            Self::Quad(ll, lr, rl, rr) => vec![ll, lr, rl, rr],
        }
    }

    fn direct(&self) -> PreparedConvolutionDirect {
        match self {
            Self::Mono(samples) => PreparedConvolutionDirect::Mono(direct_taps(samples)),
            Self::Stereo(left, right) => PreparedConvolutionDirect::Stereo {
                left: direct_taps(left),
                right: direct_taps(right),
            },
            Self::Quad(ll, lr, rl, rr) => PreparedConvolutionDirect::TrueStereo {
                ll: direct_taps(ll),
                lr: direct_taps(lr),
                rl: direct_taps(rl),
                rr: direct_taps(rr),
            },
        }
    }

    fn stage(
        &self,
        fft: &dyn realfft::RealToComplex<f32>,
        offset: usize,
        block_size: usize,
        maximum_partitions: usize,
    ) -> PreparedConvolutionStageSpectra {
        match self {
            Self::Mono(samples) => PreparedConvolutionStageSpectra::Mono(partition_samples(
                samples,
                fft,
                offset,
                block_size,
                maximum_partitions,
            )),
            Self::Stereo(left, right) => PreparedConvolutionStageSpectra::Stereo {
                left: partition_samples(left, fft, offset, block_size, maximum_partitions),
                right: partition_samples(right, fft, offset, block_size, maximum_partitions),
            },
            Self::Quad(ll, lr, rl, rr) => PreparedConvolutionStageSpectra::TrueStereo {
                ll: partition_samples(ll, fft, offset, block_size, maximum_partitions),
                lr: partition_samples(lr, fft, offset, block_size, maximum_partitions),
                rl: partition_samples(rl, fft, offset, block_size, maximum_partitions),
                rr: partition_samples(rr, fft, offset, block_size, maximum_partitions),
            },
        }
    }
}

fn direct_taps(samples: &[f32]) -> Box<[f32; CONVOLUTION_DIRECT_TAPS]> {
    let mut taps = Box::new([0.0; CONVOLUTION_DIRECT_TAPS]);
    let count = samples.len().min(CONVOLUTION_DIRECT_TAPS);
    taps[..count].copy_from_slice(&samples[..count]);
    taps
}

fn partition_samples(
    samples: &[f32],
    fft: &dyn realfft::RealToComplex<f32>,
    offset: usize,
    block_size: usize,
    maximum_partitions: usize,
) -> Box<[Box<[Complex<f32>]>]> {
    let remaining = samples.len().saturating_sub(offset);
    let partition_count = remaining.div_ceil(block_size).min(maximum_partitions);
    let fft_size = block_size * 2;
    let mut input = fft.make_input_vec();
    let mut scratch = fft.make_scratch_vec();
    let mut partitions = Vec::with_capacity(partition_count);
    for partition_index in 0..partition_count {
        let start = offset + partition_index * block_size;
        let end = (start + block_size).min(samples.len());
        input.fill(0.0);
        input[..end - start].copy_from_slice(&samples[start..end]);
        let mut buffer = fft.make_output_vec();
        fft.process_with_scratch(&mut input, &mut buffer, &mut scratch)
            .expect("fixed convolution FFT buffer sizes");
        debug_assert_eq!(buffer.len(), fft_size / 2 + 1);
        partitions.push(buffer.into_boxed_slice());
    }
    partitions.into_boxed_slice()
}
