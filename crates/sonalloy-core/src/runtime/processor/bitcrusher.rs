use crate::compiler::CompiledBitcrusherProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::super::random::{splitmix64_finalizer, unit_f32};
use super::ValueSpan;

const DITHER_SEED: u64 = 0x4249_5443_5255_5348;
const SECOND_DITHER_STREAM: u64 = 0xa5a5_a5a5_a5a5_a5a5;

pub(crate) struct BitcrusherRuntime {
    dither: bool,
    post_coefficients: Option<SvfCoefficients>,
    phase: f32,
    left: SampleHold,
    right: SampleHold,
    rng_left: u64,
    rng_right: u64,
    left_filter: SvfFilter,
    right_filter: SvfFilter,
}

struct SampleHold {
    previous_input: f32,
    held: f32,
}

impl SampleHold {
    fn next(&mut self, input: f32, fraction: Option<f32>) -> f32 {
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
            left: SampleHold {
                previous_input: 0.0,
                held: 0.0,
            },
            right: SampleHold {
                previous_input: 0.0,
                held: 0.0,
            },
            rng_left: DITHER_SEED,
            rng_right: DITHER_SEED.wrapping_add(1),
            left_filter: SvfFilter::default(),
            right_filter: SvfFilter::default(),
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
            let bit_depth = bit_depth.value_at(index, frames);
            let ratio = sample_rate_ratio.value_at(index, frames);
            let mix = mix.value_at(index, frames);
            let input = *sample;
            let fraction = self.advance_phase(ratio, input)?;
            let held = self.left.next(input, fraction);
            let wet = quantize(held, bit_depth, self.dither, &mut self.rng_left)?;
            let wet = match self.post_coefficients {
                Some(coefficients) => self.left_filter.process_with_coeffs(wet, &coefficients),
                None => wet,
            };
            *sample = mix_sample(input, wet, mix)?;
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
            return Err(invalid_state());
        }
        let frames = left.len();
        for (index, (left_sample, right_sample)) in
            left.iter_mut().zip(right.iter_mut()).enumerate()
        {
            let bit_depth = bit_depth.value_at(index, frames);
            let ratio = sample_rate_ratio.value_at(index, frames);
            let mix = mix.value_at(index, frames);
            let left_input = *left_sample;
            let right_input = *right_sample;
            let fraction = self.advance_phase(ratio, left_input)?;
            let left_held = self.left.next(left_input, fraction);
            let right_held = self.right.next(right_input, fraction);
            let left_wet = quantize(left_held, bit_depth, self.dither, &mut self.rng_left)?;
            let right_wet = quantize(right_held, bit_depth, self.dither, &mut self.rng_right)?;
            let left_wet = match self.post_coefficients {
                Some(coefficients) => self
                    .left_filter
                    .process_with_coeffs(left_wet, &coefficients),
                None => left_wet,
            };
            let right_wet = match self.post_coefficients {
                Some(coefficients) => self
                    .right_filter
                    .process_with_coeffs(right_wet, &coefficients),
                None => right_wet,
            };
            *left_sample = mix_sample(left_input, left_wet, mix)?;
            *right_sample = mix_sample(right_input, right_wet, mix)?;
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.phase = 0.0;
        self.left.previous_input = 0.0;
        self.left.held = 0.0;
        self.right.previous_input = 0.0;
        self.right.held = 0.0;
        self.rng_left = DITHER_SEED;
        self.rng_right = DITHER_SEED.wrapping_add(1);
        self.left_filter.reset();
        self.right_filter.reset();
    }

    fn advance_phase(&mut self, ratio: f32, input: f32) -> Result<Option<f32>, ProcessError> {
        if !ratio.is_finite() || !input.is_finite() || ratio <= 0.0 {
            return Err(non_finite());
        }
        self.phase += ratio;
        if self.phase >= 1.0 {
            let fraction = ((self.phase - 1.0) / ratio).clamp(0.0, 1.0);
            self.phase -= self.phase.floor();
            Ok(Some(fraction))
        } else {
            Ok(None)
        }
    }
}

fn quantize(
    input: f32,
    bit_depth: f32,
    dither: bool,
    rng_state: &mut u64,
) -> Result<f32, ProcessError> {
    if !input.is_finite() || !bit_depth.is_finite() {
        return Err(non_finite());
    }
    let half_levels = 2.0_f32.powf(bit_depth - 1.0).max(1.0);
    let step = 1.0 / half_levels;
    let dithered = if dither {
        let first = dither_sample(rng_state);
        let second = dither_sample(rng_state);
        input + (first - second) * step
    } else {
        input
    };
    let quantized_mid_riser = ((dithered * half_levels).floor() + 0.5) / half_levels;
    let normalization = if half_levels <= 1.0 {
        2.0
    } else {
        half_levels / (half_levels - 0.5)
    };
    let output = (quantized_mid_riser * normalization).clamp(-1.0, 1.0);
    if output.is_finite() {
        Ok(output)
    } else {
        Err(non_finite())
    }
}

fn dither_sample(rng_state: &mut u64) -> f32 {
    *rng_state = rng_state.wrapping_add(1);
    unit_f32(splitmix64_finalizer(*rng_state ^ SECOND_DITHER_STREAM))
}

fn mix_sample(dry: f32, wet: f32, mix: f32) -> Result<f32, ProcessError> {
    if !mix.is_finite() {
        return Err(non_finite());
    }
    let output = dry + (wet - dry) * mix;
    if output.is_finite() {
        Ok(output)
    } else {
        Err(non_finite())
    }
}

fn invalid_state() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::InvalidState,
    }
}

fn non_finite() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::NonFinite,
    }
}

#[cfg(test)]
mod tests {
    use super::BitcrusherRuntime;
    use crate::compiler::{CompiledBitcrusherParameters, CompiledBitcrusherProcessor};
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    const SAMPLE_RATE: f64 = 48_000.0;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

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

    fn sine(frequency_hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / SAMPLE_RATE;
                #[allow(clippy::cast_possible_truncation)]
                {
                    0.5 * phase.sin() as f32
                }
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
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
        let input = sine(1_000.0, 512);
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
    fn reconstruction_filter_attenuates_images() {
        let input = sine(10_000.0, 48_000);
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
        let frames = input.len();

        let mut whole = input.clone();
        let mut whole_runtime = runtime(true, Some(8_000.0));
        whole_runtime
            .process_mono(bit_depth, ratio, mix, &mut whole)
            .expect("whole block renders");

        for block_size in [1_usize, 16, 32, 128] {
            let mut split = input.clone();
            let mut split_runtime = runtime(true, Some(8_000.0));
            let mut offset = 0;
            while offset < frames {
                let end = (offset + block_size).min(frames);
                split_runtime
                    .process_mono(
                        subspan(bit_depth, offset, end, frames),
                        subspan(ratio, offset, end, frames),
                        subspan(mix, offset, end, frames),
                        &mut split[offset..end],
                    )
                    .expect("split block renders");
                offset = end;
            }
            let difference = whole
                .iter()
                .zip(&split)
                .map(|(left, right)| (left - right).abs())
                .fold(0.0_f32, f32::max);
            assert!(difference < 1.0e-5, "block {block_size}: {difference}");
        }

        whole_runtime.reset();
        let mut repeated = input;
        whole_runtime
            .process_mono(bit_depth, ratio, mix, &mut repeated)
            .expect("reset block renders");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }

    fn subspan(span: ValueSpan, offset: usize, end: usize, frames: usize) -> ValueSpan {
        ValueSpan::linear(span.value_at(offset, frames), span.value_at(end, frames))
    }
}
