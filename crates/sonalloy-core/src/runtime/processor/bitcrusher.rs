use crate::compiler::CompiledBitcrusherProcessor;
use crate::process::ProcessError;

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::super::random::{splitmix64_finalizer, unit_f32};
use super::ValueSpan;

/// Stream keys that give each channel an independent dither sequence.
const DITHER_STREAM_KEYS: [u64; 2] = [0x4249_5443_5255_5348, 0xa5a5_a5a5_a5a5_a5a5];

pub(crate) struct BitcrusherRuntime {
    dither: bool,
    post_coefficients: Option<SvfCoefficients>,
    phase: f32,
    left: BitcrusherChannel,
    right: BitcrusherChannel,
}

#[derive(Default)]
struct BitcrusherChannel {
    previous_input: f32,
    held: f32,
    dither_counter: u64,
    post_filter: SvfFilter,
}

impl BitcrusherChannel {
    fn process(
        &mut self,
        input: f32,
        fraction: Option<f32>,
        bit_depth: f32,
        mix: f32,
        dither: Option<u64>,
        post_coefficients: Option<&SvfCoefficients>,
    ) -> Result<f32, ProcessError> {
        let held = self.sample_and_hold(input, fraction);
        let dither = dither.map(|stream_key| {
            let first = self.next_dither(stream_key);
            let second = self.next_dither(stream_key);
            first - second
        });
        let wet = quantize(held, bit_depth, dither)?;
        let wet = match post_coefficients {
            Some(coefficients) => self.post_filter.process_with_coeffs(wet, coefficients),
            None => wet,
        };
        ProcessError::finite(input + (wet - input) * mix)
    }

    fn sample_and_hold(&mut self, input: f32, fraction: Option<f32>) -> f32 {
        let output = match fraction {
            Some(fraction) => {
                let interpolated = input + fraction * (self.previous_input - input);
                let previous = self.held;
                self.held = interpolated;
                previous + (interpolated - previous) * (1.0 - fraction)
            }
            None => self.held,
        };
        self.previous_input = input;
        output
    }

    fn next_dither(&mut self, stream_key: u64) -> f32 {
        self.dither_counter = self.dither_counter.wrapping_add(1);
        unit_f32(splitmix64_finalizer(self.dither_counter ^ stream_key))
    }
}

impl BitcrusherRuntime {
    pub(crate) fn new(compiled: &CompiledBitcrusherProcessor, sample_rate: f64) -> Self {
        let post_coefficients = compiled.post_filter_hz.map(|cutoff_hz| {
            SvfCoefficients::compute(
                sample_rate,
                SvfMode::LowPass,
                cutoff_hz,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
            )
        });
        Self {
            dither: compiled.dither,
            post_coefficients,
            phase: 0.0,
            left: BitcrusherChannel::default(),
            right: BitcrusherChannel::default(),
        }
    }

    pub(crate) fn process_mono(
        &mut self,
        bit_depth: ValueSpan,
        sample_rate_ratio: ValueSpan,
        mix: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let frames = buffer.len();
        for (index, sample) in buffer.iter_mut().enumerate() {
            let fraction = self.advance_phase(sample_rate_ratio.value_at(index, frames))?;
            *sample = self.left.process(
                *sample,
                fraction,
                bit_depth.value_at(index, frames),
                mix.value_at(index, frames),
                self.dither.then_some(DITHER_STREAM_KEYS[0]),
                self.post_coefficients.as_ref(),
            )?;
        }
        Ok(())
    }

    pub(crate) fn process_stereo(
        &mut self,
        bit_depth: ValueSpan,
        sample_rate_ratio: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let frames = left.len();
        for (index, (left_sample, right_sample)) in
            left.iter_mut().zip(right.iter_mut()).enumerate()
        {
            let fraction = self.advance_phase(sample_rate_ratio.value_at(index, frames))?;
            let bit_depth = bit_depth.value_at(index, frames);
            let mix = mix.value_at(index, frames);
            *left_sample = self.left.process(
                *left_sample,
                fraction,
                bit_depth,
                mix,
                self.dither.then_some(DITHER_STREAM_KEYS[0]),
                self.post_coefficients.as_ref(),
            )?;
            *right_sample = self.right.process(
                *right_sample,
                fraction,
                bit_depth,
                mix,
                self.dither.then_some(DITHER_STREAM_KEYS[1]),
                self.post_coefficients.as_ref(),
            )?;
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.phase = 0.0;
        self.left = BitcrusherChannel::default();
        self.right = BitcrusherChannel::default();
    }

    fn advance_phase(&mut self, ratio: f32) -> Result<Option<f32>, ProcessError> {
        if !ratio.is_finite() {
            return Err(ProcessError::non_finite());
        }
        self.phase += ratio;
        if self.phase >= 1.0 {
            let fraction = (self.phase - 1.0) / ratio;
            self.phase -= self.phase.floor();
            Ok(Some(fraction))
        } else {
            Ok(None)
        }
    }
}

fn quantize(input: f32, bit_depth: f32, dither: Option<f32>) -> Result<f32, ProcessError> {
    if !input.is_finite() || !bit_depth.is_finite() {
        return Err(ProcessError::non_finite());
    }
    let half_levels = 2.0_f32.powf(bit_depth - 1.0).max(1.0);
    let step = 1.0 / half_levels;
    let dithered = input + dither.unwrap_or(0.0) * step;
    let quantized_mid_riser = ((dithered * half_levels).floor() + 0.5) / half_levels;
    let normalization = if half_levels <= 1.0 {
        2.0
    } else {
        half_levels / (half_levels - 0.5)
    };
    ProcessError::finite((quantized_mid_riser * normalization).clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::BitcrusherRuntime;
    use crate::compiler::{CompiledBitcrusherParameters, CompiledBitcrusherProcessor};
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    use super::super::test_support::{
        assert_block_size_and_reset_determinism, rms, sine, span, subspan,
    };

    const SAMPLE_RATE: f64 = 48_000.0;

    fn compiled(dither: bool, post_filter_hz: Option<f32>) -> CompiledBitcrusherProcessor {
        CompiledBitcrusherProcessor {
            parameters: CompiledBitcrusherParameters {
                bit_depth: ParameterHandle::new(0),
                sample_rate_ratio: ParameterHandle::new(1),
                mix: ParameterHandle::new(2),
            },
            dither,
            post_filter_hz,
        }
    }

    fn runtime(dither: bool, post_filter_hz: Option<f32>) -> BitcrusherRuntime {
        BitcrusherRuntime::new(&compiled(dither, post_filter_hz), SAMPLE_RATE)
    }

    #[test]
    fn one_bit_depth_behaves_as_a_two_level_comparator() {
        let mut runtime = runtime(false, None);
        let mut buffer = vec![0.2, -0.6, 0.0, -0.1, 0.9, -0.9];
        runtime
            .process_mono(span(1.0), span(1.0), span(1.0), &mut buffer)
            .expect("one bit crusher renders");
        for sample in buffer {
            assert!(sample.is_finite());
            assert!((sample.abs() - 1.0).abs() < f32::EPSILON, "{sample}");
        }
    }

    #[test]
    fn tpdf_dither_is_reproducible_and_resettable() {
        let input = sine(1_000.0, 512, SAMPLE_RATE, 0.5, 0.0);
        let mut first_runtime = runtime(true, None);
        let mut first = input.clone();
        first_runtime
            .process_mono(span(4.0), span(0.5), span(1.0), &mut first)
            .expect("first dithered block renders");
        let mut second_runtime = runtime(true, None);
        let mut second = input.clone();
        second_runtime
            .process_mono(span(4.0), span(0.5), span(1.0), &mut second)
            .expect("second dithered block renders");
        assert!(
            first
                .iter()
                .zip(&second)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );

        first_runtime.reset();
        let mut repeated = input;
        first_runtime
            .process_mono(span(4.0), span(0.5), span(1.0), &mut repeated)
            .expect("reset dithered block renders");
        assert!(
            first
                .iter()
                .zip(&repeated)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }

    #[test]
    fn stereo_dither_streams_are_independent() {
        let frames = 8_192;
        let mut runtime = runtime(true, None);
        let mut left = vec![0.0_f32; frames];
        let mut right = vec![0.0_f32; frames];
        runtime
            .process_stereo(span(1.0), span(1.0), span(1.0), &mut left, &mut right)
            .expect("dithered stereo block renders");

        let covariance: f32 = left.iter().zip(&right).map(|(l, r)| l * r).sum();
        let energy: f32 = left.iter().map(|sample| sample * sample).sum();
        let correlation = covariance / energy;
        assert!(
            correlation.abs() < 0.05,
            "left/right dither correlation {correlation}"
        );
    }

    #[test]
    fn reconstruction_filter_attenuates_images() {
        let input = sine(10_000.0, 48_000, SAMPLE_RATE, 0.5, 0.0);
        let mut filtered = input.clone();
        runtime(false, Some(500.0))
            .process_mono(span(16.0), span(1.0), span(1.0), &mut filtered)
            .expect("filtered bitcrusher renders");
        let mut unfiltered = input;
        runtime(false, None)
            .process_mono(span(16.0), span(1.0), span(1.0), &mut unfiltered)
            .expect("unfiltered bitcrusher renders");
        let attenuation = 20.0 * (rms(&filtered[24_000..]) / rms(&unfiltered[24_000..])).log10();
        assert!(attenuation < -40.0, "attenuation {attenuation} dB");
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.29).sin() * 0.4)
            .collect();
        let bit_depth = ValueSpan::linear(16.0, 3.0);
        let ratio = ValueSpan::linear(1.0, 0.3);
        let mix = ValueSpan::linear(0.2, 1.0);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 32, 128],
            1.0e-5,
            |_| runtime(true, Some(8_000.0)),
            |runtime, buffer, offset, frames| {
                let end = offset + buffer.len();
                runtime
                    .process_mono(
                        subspan(bit_depth, offset, end, frames),
                        subspan(ratio, offset, end, frames),
                        subspan(mix, offset, end, frames),
                        buffer,
                    )
                    .expect("bitcrusher renders");
            },
            BitcrusherRuntime::reset,
        );
    }
}
