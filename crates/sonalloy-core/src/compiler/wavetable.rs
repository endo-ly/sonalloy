use std::path::Path;
use std::sync::Arc;

use rustfft::{FftPlanner, num_complex::Complex};
use thiserror::Error;

use sonalloy_runtime::ir::{
    PreparedWavetable, PreparedWavetableBand, PreparedWavetableFrame, WavetableSourceMetadata,
};
use sonalloy_schema::definition::{AssetReference, MonoChannelMode, WavetableFramePhaseMode};

use crate::asset::{AssetError, DownmixPhaseWarning, load_mono_audio};

const MIN_FRAME_LENGTH: usize = 64;
const MAX_FRAME_LENGTH: usize = 4096;
const MIN_STORED_FRAME_LENGTH: usize = 2048;
const MAX_FRAME_COUNT: usize = 256;
const MAX_PREPARED_BYTES: usize = 256 * 1024 * 1024;
const FUNDAMENTAL_SILENCE_FLOOR: f32 = 1.0e-7;
const MINIMUM_PHASE_FLOOR: f32 = 1.0e-7;

/// Harmonic limits of the stored wavetable bands, spaced by half an octave.
const HARMONIC_BAND_LADDER: &[usize] = &[
    1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048,
];

/// Failure while preparing a Wavetable asset.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum WavetablePreparationError {
    /// Asset resolution, verification, or decoding failed.
    #[error(transparent)]
    Asset(#[from] AssetError),
    /// The decoded sample layout cannot represent the requested table.
    #[error("wavetable layout is invalid: {0}")]
    Layout(String),
    /// The prepared table exceeds the fixed memory limit.
    #[error("prepared wavetable requires {0} bytes")]
    ResourceLimit(usize),
    /// FFT or table generation produced invalid data.
    #[error("wavetable preparation failed: {0}")]
    Preparation(String),
    /// Every source frame is silent.
    #[error("wavetable asset contains no audible frame")]
    Silent,
}

/// Prepared Wavetable tables together with any downmix phase warning.
#[derive(Debug, Clone)]
pub(crate) struct PreparedWavetableAsset {
    pub(crate) wavetable: Arc<PreparedWavetable>,
    pub(crate) phase_warning: Option<DownmixPhaseWarning>,
}

/// Decode and prepare one Wavetable asset without sample-rate conversion.
pub(crate) fn prepare_wavetable_asset(
    reference: &AssetReference,
    definition_base_dir: &Path,
    frame_length: usize,
    channel_mode: MonoChannelMode,
    frame_phase_mode: WavetableFramePhaseMode,
) -> Result<PreparedWavetableAsset, WavetablePreparationError> {
    if !(MIN_FRAME_LENGTH..=MAX_FRAME_LENGTH).contains(&frame_length)
        || !frame_length.is_power_of_two()
    {
        return Err(WavetablePreparationError::Layout(format!(
            "frame length must be a power of two between {MIN_FRAME_LENGTH} and {MAX_FRAME_LENGTH}, got {frame_length}"
        )));
    }

    let source = load_mono_audio(reference, definition_base_dir, channel_mode)?;
    if source.samples.is_empty() || source.samples.len() % frame_length != 0 {
        return Err(WavetablePreparationError::Layout(format!(
            "decoded sample count {} is not divisible by frame length {frame_length}",
            source.samples.len()
        )));
    }
    let frame_count = source.samples.len() / frame_length;
    if !(1..=MAX_FRAME_COUNT).contains(&frame_count) {
        return Err(WavetablePreparationError::Layout(format!(
            "frame count must be between 1 and {MAX_FRAME_COUNT}, got {frame_count}"
        )));
    }

    let stored_frame_length = frame_length.max(MIN_STORED_FRAME_LENGTH);
    let band_limits = band_limits(frame_length);
    let prepared_bytes = band_limits
        .len()
        .checked_mul(frame_count)
        .and_then(|value| value.checked_mul(stored_frame_length + 3))
        .and_then(|value| value.checked_mul(std::mem::size_of::<f32>()))
        .ok_or(WavetablePreparationError::ResourceLimit(usize::MAX))?;
    if prepared_bytes >= MAX_PREPARED_BYTES {
        return Err(WavetablePreparationError::ResourceLimit(prepared_bytes));
    }

    if source.samples.iter().all(|sample| *sample == 0.0) {
        return Err(WavetablePreparationError::Silent);
    }

    let mut planner = FftPlanner::<f32>::new();
    let forward_input = planner.plan_fft_forward(frame_length);
    let inverse_stored = planner.plan_fft_inverse(stored_frame_length);
    #[allow(clippy::cast_precision_loss)]
    let scale = 1.0 / frame_length as f32;
    let mut padded_frames = Vec::with_capacity(frame_count);
    for source_frame in source.samples.chunks_exact(frame_length) {
        let mut input = source_frame
            .iter()
            .copied()
            .map(|sample| Complex::new(sample, 0.0))
            .collect::<Vec<_>>();
        forward_input.process(&mut input);
        input[0] = Complex::new(0.0, 0.0);
        normalize_frame_phase(&mut input, frame_phase_mode, &mut planner)?;
        padded_frames.push(pad_spectrum(&input, stored_frame_length));
    }
    let mut stored = vec![Complex::new(0.0, 0.0); stored_frame_length];
    let mut bands = Vec::with_capacity(band_limits.len());
    for max_harmonic in band_limits {
        let mut frames = Vec::with_capacity(frame_count);
        for padded in &padded_frames {
            stored.copy_from_slice(padded);
            taper_band(&mut stored, max_harmonic, stored_frame_length);
            inverse_stored.process(&mut stored);
            let mut samples = Vec::with_capacity(stored_frame_length);
            for value in &stored {
                let sample = value.re * scale;
                if !sample.is_finite() {
                    return Err(WavetablePreparationError::Preparation(
                        "inverse FFT produced a non-finite sample".to_owned(),
                    ));
                }
                samples.push(sample);
            }
            let mut guarded = Vec::with_capacity(stored_frame_length + 3);
            guarded.push(*samples.last().ok_or_else(|| {
                WavetablePreparationError::Preparation("prepared frame is empty".to_owned())
            })?);
            guarded.extend_from_slice(&samples);
            guarded.push(samples[0]);
            guarded.push(samples[1]);
            frames.push(PreparedWavetableFrame {
                guarded_samples: guarded.into_boxed_slice(),
            });
        }
        bands.push(PreparedWavetableBand {
            max_harmonic,
            frames: frames.into_boxed_slice(),
        });
    }

    Ok(PreparedWavetableAsset {
        wavetable: Arc::new(PreparedWavetable {
            frame_length: stored_frame_length,
            frame_count,
            bands: bands.into_boxed_slice(),
            source_metadata: WavetableSourceMetadata {
                source_sample_rate: source.sample_rate,
                source_channels: source.channels,
                bits_per_sample: source.bits_per_sample,
                source_frames: source.source_frames,
            },
        }),
        phase_warning: source.phase_warning,
    })
}

fn band_limits(frame_length: usize) -> Vec<usize> {
    let maximum = frame_length / 2;
    HARMONIC_BAND_LADDER
        .iter()
        .copied()
        .filter(|harmonic| *harmonic <= maximum)
        .collect()
}

/// Zero-pad a real spectrum of length `input` to `output` complex bins.
fn pad_spectrum(input: &[Complex<f32>], output_length: usize) -> Vec<Complex<f32>> {
    let input_length = input.len();
    if input_length == output_length {
        return input.to_vec();
    }
    let mut output = vec![Complex::new(0.0, 0.0); output_length];
    let nyquist = input_length / 2;
    for bin in 1..nyquist {
        output[bin] = input[bin];
        output[output_length - bin] = input[input_length - bin];
    }
    let shared_nyquist = Complex::new(f32::midpoint(input[nyquist].re, 0.0), 0.0);
    output[nyquist] = shared_nyquist;
    output[output_length - nyquist] = shared_nyquist;
    output
}

/// Apply the raised-cosine attenuation above the band's harmonic limit.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn taper_band(spectrum: &mut [Complex<f32>], max_harmonic: usize, stored_length: usize) {
    let width = if max_harmonic <= 2 {
        0
    } else {
        let width = (0.10 * max_harmonic as f32).floor() as usize;
        width.clamp(1, 8)
    };
    let start = max_harmonic + 1 - width;
    let width_f32 = width as f32;
    for harmonic in 1..=stored_length / 2 {
        let gain = if harmonic <= max_harmonic {
            if width == 0 || harmonic < start {
                1.0
            } else {
                let argument =
                    std::f32::consts::PI * (harmonic - start + 1) as f32 / (width_f32 + 1.0);
                f32::midpoint(1.0, argument.cos())
            }
        } else {
            0.0
        };
        spectrum[harmonic] *= gain;
        if harmonic != stored_length - harmonic {
            spectrum[stored_length - harmonic] *= gain;
        }
    }
}

fn normalize_frame_phase(
    spectrum: &mut [Complex<f32>],
    mode: WavetableFramePhaseMode,
    planner: &mut FftPlanner<f32>,
) -> Result<(), WavetablePreparationError> {
    match mode {
        WavetableFramePhaseMode::Preserve => Ok(()),
        WavetableFramePhaseMode::AlignFundamental => {
            align_fundamental(spectrum);
            Ok(())
        }
        WavetableFramePhaseMode::MinimumPhase => minimum_phase(spectrum, planner),
    }
}

#[allow(clippy::cast_precision_loss)]
fn align_fundamental(spectrum: &mut [Complex<f32>]) {
    let length = spectrum.len();
    let nyquist = length / 2;
    let fundamental = spectrum[1];
    if fundamental.norm() <= FUNDAMENTAL_SILENCE_FLOOR {
        return;
    }
    let rotation = -(fundamental.im.atan2(fundamental.re) + std::f32::consts::FRAC_PI_2);
    for bin in 1..nyquist {
        let angle = rotation * bin as f32;
        let (sin, cos) = angle.sin_cos();
        let rotated = spectrum[bin] * Complex::new(cos, sin);
        spectrum[bin] = rotated;
        spectrum[length - bin] = rotated.conj();
    }
    let nyquist_cosine = (rotation * nyquist as f32).cos();
    if nyquist_cosine < 0.0 {
        spectrum[nyquist] = Complex::new(-spectrum[nyquist].re, 0.0);
    } else {
        spectrum[nyquist] = Complex::new(spectrum[nyquist].re, 0.0);
    }
}

#[allow(clippy::cast_precision_loss)]
fn minimum_phase(
    spectrum: &mut [Complex<f32>],
    planner: &mut FftPlanner<f32>,
) -> Result<(), WavetablePreparationError> {
    let length = spectrum.len();
    let forward = planner.plan_fft_forward(length);
    let inverse = planner.plan_fft_inverse(length);
    let scale = 1.0 / length as f32;
    let mut cepstrum = spectrum
        .iter()
        .map(|value| Complex::new(value.norm().max(MINIMUM_PHASE_FLOOR).ln(), 0.0))
        .collect::<Vec<_>>();
    inverse.process(&mut cepstrum);
    for value in &mut cepstrum {
        value.re *= scale;
        value.im *= scale;
    }
    let nyquist = length / 2;
    for (index, value) in cepstrum.iter_mut().enumerate() {
        let window = if index == 0 || index == nyquist {
            1.0
        } else if index < nyquist {
            2.0
        } else {
            0.0
        };
        value.re *= window;
        value.im *= window;
    }
    forward.process(&mut cepstrum);
    for (output, value) in spectrum.iter_mut().zip(cepstrum) {
        let magnitude = value.re.exp();
        if !magnitude.is_finite() || !value.im.is_finite() {
            return Err(WavetablePreparationError::Preparation(
                "minimum-phase conversion produced a non-finite bin".to_owned(),
            ));
        }
        let (sin, cos) = value.im.sin_cos();
        *output = Complex::new(magnitude * cos, magnitude * sin);
    }
    spectrum[0] = Complex::new(0.0, 0.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{HARMONIC_BAND_LADDER, band_limits, pad_spectrum};
    use rustfft::num_complex::Complex;

    #[test]
    fn band_limits_follow_the_half_octave_ladder() {
        assert_eq!(band_limits(64), vec![1, 2, 3, 4, 6, 8, 12, 16, 24, 32]);
        assert_eq!(
            band_limits(2048),
            HARMONIC_BAND_LADDER
                .iter()
                .copied()
                .filter(|harmonic| *harmonic <= 1024)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn spectrum_padding_splits_the_nyquist_bin() {
        let mut input = vec![Complex::new(0.0, 0.0); 64];
        input[1] = Complex::new(1.0, 0.5);
        input[63] = input[1].conj();
        input[32] = Complex::new(0.5, 0.0);
        let padded = pad_spectrum(&input, 2048);
        assert_eq!(padded[1], input[1]);
        assert_eq!(padded[2047], input[63]);
        assert_eq!(padded[32], Complex::new(0.25, 0.0));
        assert_eq!(padded[2048 - 32], Complex::new(0.25, 0.0));
    }
}
