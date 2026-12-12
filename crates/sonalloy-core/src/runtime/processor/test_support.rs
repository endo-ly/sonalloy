//! Helpers shared by processor unit tests.

use crate::runtime::modulation::ValueSpan;

/// Constant span covering one value.
pub(crate) fn span(value: f32) -> ValueSpan {
    ValueSpan::linear(value, value)
}

/// Linear span covering the `offset..end` part of a wider span.
pub(crate) fn subspan(span: ValueSpan, offset: usize, end: usize, frames: usize) -> ValueSpan {
    ValueSpan::linear(span.value_at(offset, frames), span.value_at(end, frames))
}

/// Sine test signal with the requested amplitude and phase offset in radians.
pub(crate) fn sine(
    frequency_hz: f64,
    frames: usize,
    sample_rate: f64,
    amplitude: f32,
    phase_offset: f64,
) -> Vec<f32> {
    (0..frames)
        .map(|index| {
            #[allow(clippy::cast_precision_loss)]
            let position = std::f64::consts::TAU * frequency_hz * index as f64 / sample_rate;
            #[allow(clippy::cast_possible_truncation)]
            {
                amplitude * (position + phase_offset).sin() as f32
            }
        })
        .collect()
}

/// Root mean square of a sample block.
pub(crate) fn rms(samples: &[f32]) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let count = samples.len() as f32;
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
}

/// Rectangular-window single-frequency DFT amplitude (`2 / N * |X(f)|`).
pub(crate) fn dft_amplitude(samples: &[f32], sample_rate: f64, frequency_hz: f64) -> f64 {
    let mut real = 0.0_f64;
    let mut imaginary = 0.0_f64;
    for (index, sample) in samples.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let phase = std::f64::consts::TAU * frequency_hz * index as f64 / sample_rate;
        let (sine, cosine) = phase.sin_cos();
        real += f64::from(*sample) * cosine;
        imaginary -= f64::from(*sample) * sine;
    }
    #[allow(clippy::cast_precision_loss)]
    let scale = 2.0 / samples.len() as f64;
    scale * real.hypot(imaginary)
}

/// Assert that external block partitioning and a reset reproduce the same output.
pub(crate) fn assert_block_size_and_reset_determinism<R>(
    input: &[f32],
    block_sizes: &[usize],
    tolerance: f32,
    mut make_runtime: impl FnMut(usize) -> R,
    mut process: impl FnMut(&mut R, &mut [f32], usize, usize),
    mut reset: impl FnMut(&mut R),
) {
    let frames = input.len();
    assert!(frames > 0, "determinism check needs input");

    let mut whole_runtime = make_runtime(frames);
    let mut whole = input.to_vec();
    process(&mut whole_runtime, &mut whole, 0, frames);

    for &block_size in block_sizes {
        assert!(block_size > 0, "block size must be positive");
        let mut runtime = make_runtime(block_size);
        let mut split = input.to_vec();
        let mut offset = 0;
        while offset < frames {
            let end = (offset + block_size).min(frames);
            process(&mut runtime, &mut split[offset..end], offset, frames);
            offset = end;
        }
        let difference = whole
            .iter()
            .zip(&split)
            .map(|(left, right)| (left - right).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            difference <= tolerance,
            "block size {block_size} differs by {difference}"
        );
    }

    reset(&mut whole_runtime);
    let mut repeated = input.to_vec();
    process(&mut whole_runtime, &mut repeated, 0, frames);
    assert!(
        whole
            .iter()
            .zip(&repeated)
            .all(|(left, right)| left.to_bits() == right.to_bits()),
        "reset did not reproduce the initial output"
    );
}
