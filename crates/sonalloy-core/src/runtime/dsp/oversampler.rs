//! Half-band polyphase IIR oversampling.

use crate::definition::OversamplingModeDefinition;

/// Number of 1x frames grouped into one oversampled processing chunk.
pub(crate) const OVERSAMPLER_CHUNK_FRAMES: usize = 32;
/// Largest oversampled chunk produced by [`MonoOversampler`].
pub(crate) const MAX_OVERSAMPLED_FRAMES: usize = OVERSAMPLER_CHUNK_FRAMES * 4;

const STAGE1_A0: [f64; 4] = [
    0.040_633_460_924,
    0.300_757_055_992,
    0.609_524_314_896,
    0.849_223_810_392,
];
const STAGE1_A1: [f64; 4] = [
    0.150_505_129_023,
    0.460_774_504_961,
    0.738_503_841_119,
    0.949_742_783_705,
];
const STAGE2_A0: [f64; 2] = [0.046_348_300_465, 0.411_986_516_014];
const STAGE2_A1: [f64; 2] = [0.183_358_170_316, 0.757_790_030_715];

/// Oversampling factor requested by a Definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum OversamplingFactor {
    /// Process at the engine sample rate.
    #[default]
    None,
    /// Process at twice the engine sample rate.
    X2,
    /// Process at four times the engine sample rate.
    X4,
}

impl OversamplingFactor {
    /// Number of oversampled frames produced for each engine-rate frame.
    #[inline]
    pub(crate) const fn multiplier(self) -> usize {
        match self {
            Self::None => 1,
            Self::X2 => 2,
            Self::X4 => 4,
        }
    }

    /// Oversampling factor as a `f64` scale for sample-rate arithmetic.
    #[inline]
    pub(crate) const fn multiplier_f64(self) -> f64 {
        match self {
            Self::None => 1.0,
            Self::X2 => 2.0,
            Self::X4 => 4.0,
        }
    }

    /// Oversampling factor as an `f32` scale for chunk arithmetic.
    #[inline]
    pub(crate) const fn multiplier_f32(self) -> f32 {
        match self {
            Self::None => 1.0,
            Self::X2 => 2.0,
            Self::X4 => 4.0,
        }
    }
}

impl From<OversamplingModeDefinition> for OversamplingFactor {
    fn from(value: OversamplingModeDefinition) -> Self {
        match value {
            OversamplingModeDefinition::None => Self::None,
            OversamplingModeDefinition::X2 => Self::X2,
            OversamplingModeDefinition::X4 => Self::X4,
        }
    }
}

#[derive(Debug, Clone)]
struct AllpassChain<const N: usize> {
    coeffs: [f64; N],
    x1: [f64; N],
    y1: [f64; N],
}

impl<const N: usize> AllpassChain<N> {
    fn new(coeffs: [f64; N]) -> Self {
        Self {
            coeffs,
            x1: [0.0; N],
            y1: [0.0; N],
        }
    }

    fn reset(&mut self) {
        self.x1 = [0.0; N];
        self.y1 = [0.0; N];
    }

    #[inline]
    fn process(&mut self, input: f64) -> f64 {
        let mut value = input;
        for index in 0..N {
            let coefficient = self.coeffs[index];
            let output = coefficient * (value - self.y1[index]) + self.x1[index];
            self.x1[index] = value;
            self.y1[index] = output;
            value = output;
        }
        value
    }
}

#[derive(Debug, Clone)]
struct Halfband2x<const N: usize> {
    up_a0: AllpassChain<N>,
    up_a1: AllpassChain<N>,
    down_a0: AllpassChain<N>,
    down_a1: AllpassChain<N>,
    down_previous_odd: f32,
}

impl<const N: usize> Halfband2x<N> {
    fn new(a0: [f64; N], a1: [f64; N]) -> Self {
        Self {
            up_a0: AllpassChain::new(a0),
            up_a1: AllpassChain::new(a1),
            down_a0: AllpassChain::new(a0),
            down_a1: AllpassChain::new(a1),
            down_previous_odd: 0.0,
        }
    }

    fn reset(&mut self) {
        self.up_a0.reset();
        self.up_a1.reset();
        self.down_a0.reset();
        self.down_a1.reset();
        self.down_previous_odd = 0.0;
    }

    #[inline]
    fn upsample(&mut self, input: f32) -> (f32, f32) {
        let x = f64::from(input);
        #[allow(clippy::cast_possible_truncation)]
        {
            (self.up_a0.process(x) as f32, self.up_a1.process(x) as f32)
        }
    }

    #[inline]
    fn downsample(&mut self, even: f32, odd: f32) -> f32 {
        let sum = self.down_a0.process(f64::from(even))
            + self.down_a1.process(f64::from(self.down_previous_odd));
        self.down_previous_odd = odd;
        #[allow(clippy::cast_possible_truncation)]
        {
            (0.5 * sum) as f32
        }
    }

    fn upsample_slice(&mut self, input: &[f32], output: &mut [f32]) {
        debug_assert_eq!(output.len(), input.len() * 2);
        for (index, sample) in input.iter().enumerate() {
            let (even, odd) = self.upsample(*sample);
            output[index * 2] = even;
            output[index * 2 + 1] = odd;
        }
    }

    fn downsample_slice(&mut self, input: &[f32], output: &mut [f32]) {
        debug_assert_eq!(input.len(), output.len() * 2);
        for (index, sample) in output.iter_mut().enumerate() {
            *sample = self.downsample(input[index * 2], input[index * 2 + 1]);
        }
    }
}

/// Zero-allocation 2x/4x oversampler for one mono signal path.
#[derive(Debug, Clone)]
pub(crate) struct MonoOversampler {
    factor: OversamplingFactor,
    stage1: Halfband2x<4>,
    stage2: Halfband2x<2>,
    buf_2x: [f32; OVERSAMPLER_CHUNK_FRAMES * 2],
    buf_4x: [f32; MAX_OVERSAMPLED_FRAMES],
}

impl MonoOversampler {
    /// Create an oversampler configured for `factor`.
    pub(crate) fn new(factor: OversamplingFactor) -> Self {
        Self {
            factor,
            stage1: Halfband2x::new(STAGE1_A0, STAGE1_A1),
            stage2: Halfband2x::new(STAGE2_A0, STAGE2_A1),
            buf_2x: [0.0; OVERSAMPLER_CHUNK_FRAMES * 2],
            buf_4x: [0.0; MAX_OVERSAMPLED_FRAMES],
        }
    }

    /// Return the configured factor.
    #[inline]
    pub(crate) const fn factor(&self) -> OversamplingFactor {
        self.factor
    }

    /// Clear every filter state and scratch sample.
    pub(crate) fn reset(&mut self) {
        self.stage1.reset();
        self.stage2.reset();
        self.buf_2x = [0.0; OVERSAMPLER_CHUNK_FRAMES * 2];
        self.buf_4x = [0.0; MAX_OVERSAMPLED_FRAMES];
    }

    /// Process engine-rate frames with `process_os` applied at the oversampled rate.
    ///
    /// `process_os` receives the oversampled chunk and the engine-rate offset of the chunk
    /// within the supplied block.
    pub(crate) fn process_block<F>(&mut self, input: &[f32], output: &mut [f32], mut process_os: F)
    where
        F: FnMut(&mut [f32], usize),
    {
        let frames = input.len().min(output.len());
        let mut offset = 0;
        while offset < frames {
            let chunk = (frames - offset).min(OVERSAMPLER_CHUNK_FRAMES);
            let input_chunk = &input[offset..offset + chunk];
            let output_chunk = &mut output[offset..offset + chunk];
            match self.factor {
                OversamplingFactor::None => {
                    output_chunk.copy_from_slice(input_chunk);
                    process_os(output_chunk, offset);
                }
                OversamplingFactor::X2 => {
                    self.stage1
                        .upsample_slice(input_chunk, &mut self.buf_2x[..chunk * 2]);
                    process_os(&mut self.buf_2x[..chunk * 2], offset);
                    self.stage1
                        .downsample_slice(&self.buf_2x[..chunk * 2], output_chunk);
                }
                OversamplingFactor::X4 => {
                    self.stage1
                        .upsample_slice(input_chunk, &mut self.buf_2x[..chunk * 2]);
                    self.stage2
                        .upsample_slice(&self.buf_2x[..chunk * 2], &mut self.buf_4x[..chunk * 4]);
                    process_os(&mut self.buf_4x[..chunk * 4], offset);
                    self.stage2
                        .downsample_slice(&self.buf_4x[..chunk * 4], &mut self.buf_2x[..chunk * 2]);
                    self.stage1
                        .downsample_slice(&self.buf_2x[..chunk * 2], output_chunk);
                }
            }
            offset += chunk;
        }
    }

    /// Downsample an already oversampled mono signal without applying an upsampler.
    pub(crate) fn downsample_block_from_os(&mut self, input: &[f32], output: &mut [f32]) {
        let multiplier = self.factor.multiplier();
        let frames = output.len().min(input.len() / multiplier);
        let mut offset = 0;
        while offset < frames {
            let chunk = (frames - offset).min(OVERSAMPLER_CHUNK_FRAMES);
            let input_chunk = &input[offset * multiplier..(offset + chunk) * multiplier];
            let output_chunk = &mut output[offset..offset + chunk];
            match self.factor {
                OversamplingFactor::None => output_chunk.copy_from_slice(input_chunk),
                OversamplingFactor::X2 => self.stage1.downsample_slice(input_chunk, output_chunk),
                OversamplingFactor::X4 => {
                    self.stage2
                        .downsample_slice(input_chunk, &mut self.buf_2x[..chunk * 2]);
                    self.stage1
                        .downsample_slice(&self.buf_2x[..chunk * 2], output_chunk);
                }
            }
            offset += chunk;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MonoOversampler, OVERSAMPLER_CHUNK_FRAMES, OversamplingFactor};

    const SAMPLE_RATE: f32 = 48_000.0;

    fn sine(frequency_hz: f32, sample_rate: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * f64::from(frequency_hz) * index as f64
                    / f64::from(sample_rate);
                #[allow(clippy::cast_possible_truncation)]
                {
                    phase.sin() as f32
                }
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    fn identity(_: &mut [f32], _: usize) {}

    #[test]
    fn passband_gain_is_flat_and_stopband_is_attenuated() {
        for factor in [OversamplingFactor::X2, OversamplingFactor::X4] {
            let mut oversampler = MonoOversampler::new(factor);
            let input = sine(2_000.0, SAMPLE_RATE, 8_192);
            let mut output = vec![0.0; input.len()];
            oversampler.process_block(&input, &mut output, identity);
            let settled = &output[2_048..];
            assert!(settled.iter().all(|sample| sample.is_finite()));
            assert!((rms(settled) / rms(&input[2_048..]) - 1.0).abs() < 0.01);
        }

        for (factor, oversampled_rate) in [
            (OversamplingFactor::X2, SAMPLE_RATE * 2.0),
            (OversamplingFactor::X4, SAMPLE_RATE * 4.0),
        ] {
            let mut oversampler = MonoOversampler::new(factor);
            let stopband_hz = 0.4 * oversampled_rate;
            let input = sine(stopband_hz, oversampled_rate, 8_192);
            let mut output = vec![0.0; input.len() / factor.multiplier()];
            oversampler.downsample_block_from_os(&input, &mut output);
            let settled = &output[1_024..];
            assert!(settled.iter().all(|sample| sample.is_finite()));
            let attenuation = 20.0 * (rms(settled) / rms(&input[1_024..])).log10();
            assert!(
                attenuation < -96.0,
                "{factor:?} attenuation {attenuation} dB"
            );
        }
    }

    #[test]
    fn block_partitioning_does_not_change_the_output() {
        let input = sine(3_000.0, SAMPLE_RATE, 512);
        let mut reference = vec![0.0; input.len()];
        let mut whole = MonoOversampler::new(OversamplingFactor::X4);
        let mut state = 0.0_f32;
        whole.process_block(&input, &mut reference, |samples, _| {
            for sample in samples {
                state = 0.7 * state + 0.3 * *sample;
                *sample = (2.0 * state).tanh();
            }
        });

        for chunk in [1_usize, 7, OVERSAMPLER_CHUNK_FRAMES, 128] {
            let mut candidate = vec![0.0; input.len()];
            let mut split = MonoOversampler::new(OversamplingFactor::X4);
            let mut state = 0.0_f32;
            let mut offset = 0;
            while offset < input.len() {
                let end = (offset + chunk).min(input.len());
                split.process_block(
                    &input[offset..end],
                    &mut candidate[offset..end],
                    |samples, _| {
                        for sample in samples {
                            state = 0.7 * state + 0.3 * *sample;
                            *sample = (2.0 * state).tanh();
                        }
                    },
                );
                offset = end;
            }
            for (expected, actual) in reference.iter().zip(&candidate) {
                assert!(
                    (expected - actual).abs() < 1.0e-6,
                    "chunk {chunk}: {expected} != {actual}"
                );
            }
        }
    }

    #[test]
    fn reset_reproduces_the_initial_output() {
        let input = sine(7_000.0, SAMPLE_RATE, 256);
        let mut oversampler = MonoOversampler::new(OversamplingFactor::X2);
        let mut first = vec![0.0; input.len()];
        oversampler.process_block(&input, &mut first, identity);
        oversampler.reset();
        let mut second = vec![0.0; input.len()];
        oversampler.process_block(&input, &mut second, identity);
        assert_eq!(first, second);
    }
}
