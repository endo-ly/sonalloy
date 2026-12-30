use crate::ir::{CompiledEqProcessor, GeneratorOutputMode};
use crate::process::ProcessError;
use sonalloy_schema::definition::EqSlopeDefinition;

use super::super::dsp::{BiquadCoefficients, BiquadState};
use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::ValueSpan;

const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;
const CASCADE_Q: [f32; 2] = [0.541_196_1, 1.306_562_9];

struct FilterSection {
    coefficients: [SvfCoefficients; 2],
    stages: usize,
}

impl FilterSection {
    fn new(sample_rate: f32, mode: SvfMode, cutoff_hz: f32, slope: EqSlopeDefinition) -> Self {
        let stage = |q| SvfCoefficients::compute(f64::from(sample_rate), mode, cutoff_hz, q, 0.0);
        match slope {
            EqSlopeDefinition::Db12 => Self {
                coefficients: [stage(BUTTERWORTH_Q), SvfCoefficients::default()],
                stages: 1,
            },
            EqSlopeDefinition::Db24 => Self {
                coefficients: [stage(CASCADE_Q[0]), stage(CASCADE_Q[1])],
                stages: 2,
            },
        }
    }

    fn process(&self, states: &mut [SvfFilter; 2], input: f32) -> f32 {
        states
            .iter_mut()
            .zip(&self.coefficients)
            .take(self.stages)
            .fold(input, |value, (state, coefficients)| {
                state.process_with_coeffs(value, coefficients)
            })
    }
}

/// Fixed band layout shared by every channel.
struct EqBands {
    sample_rate: f32,
    low_frequency_hz: f32,
    mid_frequency_hz: f32,
    mid_q: f32,
    high_frequency_hz: f32,
    high_pass: Option<FilterSection>,
    low_pass: Option<FilterSection>,
}

#[derive(Clone, Copy)]
struct BandCoefficients {
    low: BiquadCoefficients,
    mid: BiquadCoefficients,
    high: BiquadCoefficients,
}

impl EqBands {
    fn coefficients(
        &self,
        low_gain_db: f32,
        mid_gain_db: f32,
        high_gain_db: f32,
        low_q: f32,
        high_q: f32,
    ) -> Result<BandCoefficients, ProcessError> {
        Ok(BandCoefficients {
            low: BiquadCoefficients::matched_low_shelf(
                self.sample_rate,
                self.low_frequency_hz,
                low_q,
                low_gain_db,
            )?,
            mid: BiquadCoefficients::matched_peaking(
                self.sample_rate,
                self.mid_frequency_hz,
                self.mid_q,
                mid_gain_db,
            )?,
            high: BiquadCoefficients::matched_high_shelf(
                self.sample_rate,
                self.high_frequency_hz,
                high_q,
                high_gain_db,
            )?,
        })
    }
}

/// Gain and Q spans of the three equalizer bands for one render span.
#[derive(Clone, Copy)]
pub(crate) struct EqSpans {
    pub(crate) low_gain_db: ValueSpan,
    pub(crate) mid_gain_db: ValueSpan,
    pub(crate) high_gain_db: ValueSpan,
    pub(crate) low_q: ValueSpan,
    pub(crate) high_q: ValueSpan,
}

impl EqSpans {
    /// Resolve per-frame band coefficients, evaluating them once when every span is constant.
    fn resolver(
        self,
        bands: &EqBands,
        frames: usize,
    ) -> Result<impl FnMut(usize) -> Result<BandCoefficients, ProcessError> + '_, ProcessError>
    {
        let constant = if self.low_gain_db.is_constant()
            && self.mid_gain_db.is_constant()
            && self.high_gain_db.is_constant()
            && self.low_q.is_constant()
            && self.high_q.is_constant()
        {
            Some(bands.coefficients(
                self.low_gain_db.start,
                self.mid_gain_db.start,
                self.high_gain_db.start,
                self.low_q.start,
                self.high_q.start,
            )?)
        } else {
            None
        };
        Ok(move |index| match constant {
            Some(coefficients) => Ok(coefficients),
            None => bands.coefficients(
                self.low_gain_db.value_at(index, frames),
                self.mid_gain_db.value_at(index, frames),
                self.high_gain_db.value_at(index, frames),
                self.low_q.value_at(index, frames),
                self.high_q.value_at(index, frames),
            ),
        })
    }
}

struct EqChannel {
    high_pass: [SvfFilter; 2],
    low: BiquadState,
    mid: BiquadState,
    high: BiquadState,
    low_pass: [SvfFilter; 2],
}

impl EqChannel {
    fn new() -> Self {
        Self {
            high_pass: [SvfFilter::default(); 2],
            low: BiquadState::default(),
            mid: BiquadState::default(),
            high: BiquadState::default(),
            low_pass: [SvfFilter::default(); 2],
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn process(
        &mut self,
        bands: &EqBands,
        input: f32,
        coefficients: BandCoefficients,
    ) -> Result<f32, ProcessError> {
        let mut value = input;
        if let Some(section) = &bands.high_pass {
            value = section.process(&mut self.high_pass, value);
        }
        value = self.low.process(coefficients.low, value)?;
        value = self.mid.process(coefficients.mid, value)?;
        value = self.high.process(coefficients.high, value)?;
        if let Some(section) = &bands.low_pass {
            value = section.process(&mut self.low_pass, value);
        }
        ProcessError::finite(value)
    }
}

pub(crate) struct EqRuntime {
    bands: EqBands,
    left: EqChannel,
    right: Option<EqChannel>,
}

impl EqRuntime {
    pub(crate) fn new(
        compiled: &CompiledEqProcessor,
        sample_rate: f32,
        output_mode: GeneratorOutputMode,
    ) -> Self {
        let section = |cutoff_hz: Option<f32>, mode, slope| {
            cutoff_hz.map(|cutoff_hz| FilterSection::new(sample_rate, mode, cutoff_hz, slope))
        };
        Self {
            bands: EqBands {
                sample_rate,
                low_frequency_hz: compiled.low_frequency_hz,
                mid_frequency_hz: compiled.mid_frequency_hz,
                mid_q: compiled.mid_q,
                high_frequency_hz: compiled.high_frequency_hz,
                high_pass: section(
                    compiled.high_pass_hz,
                    SvfMode::HighPass,
                    compiled.high_pass_slope,
                ),
                low_pass: section(
                    compiled.low_pass_hz,
                    SvfMode::LowPass,
                    compiled.low_pass_slope,
                ),
            },
            left: EqChannel::new(),
            right: matches!(output_mode, GeneratorOutputMode::Stereo).then(EqChannel::new),
        }
    }

    pub(crate) fn process_mono(
        &mut self,
        spans: EqSpans,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let mut coefficients = spans.resolver(&self.bands, buffer.len())?;
        for (index, sample) in buffer.iter_mut().enumerate() {
            *sample = self
                .left
                .process(&self.bands, *sample, coefficients(index)?)?;
        }
        Ok(())
    }

    pub(crate) fn process_stereo(
        &mut self,
        spans: EqSpans,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let right_channel = self
            .right
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        let mut coefficients = spans.resolver(&self.bands, left.len())?;
        for (index, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let current = coefficients(index)?;
            *left = self.left.process(&self.bands, *left, current)?;
            *right = right_channel.process(&self.bands, *right, current)?;
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        if let Some(right) = &mut self.right {
            right.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EqRuntime, EqSpans};
    use crate::ir::{CompiledEqParameters, CompiledEqProcessor, GeneratorOutputMode};
    use crate::modulation::ValueSpan;
    use sonalloy_schema::definition::EqSlopeDefinition;
    use sonalloy_schema::parameter::ParameterHandle;

    use super::super::test_support::{
        assert_block_size_and_reset_determinism, rms, sine, span, subspan,
    };

    fn compiled(
        high_pass_hz: Option<f32>,
        high_pass_slope: EqSlopeDefinition,
        low_pass_hz: Option<f32>,
        low_pass_slope: EqSlopeDefinition,
    ) -> CompiledEqProcessor {
        CompiledEqProcessor {
            low_frequency_hz: 100.0,
            mid_frequency_hz: 1_000.0,
            mid_q: 1.0,
            high_frequency_hz: 8_000.0,
            high_pass_hz,
            high_pass_slope,
            low_pass_hz,
            low_pass_slope,
            parameters: CompiledEqParameters {
                low_gain_db: ParameterHandle::new(0),
                low_q: ParameterHandle::new(1),
                mid_gain_db: ParameterHandle::new(2),
                high_gain_db: ParameterHandle::new(3),
                high_q: ParameterHandle::new(4),
            },
        }
    }

    fn runtime(
        high_pass_hz: Option<f32>,
        high_pass_slope: EqSlopeDefinition,
        low_pass_hz: Option<f32>,
        low_pass_slope: EqSlopeDefinition,
    ) -> EqRuntime {
        EqRuntime::new(
            &compiled(high_pass_hz, high_pass_slope, low_pass_hz, low_pass_slope),
            48_000.0,
            GeneratorOutputMode::Mono,
        )
    }

    fn attenuation_db(
        high_pass_hz: Option<f32>,
        high_pass_slope: EqSlopeDefinition,
        low_pass_hz: Option<f32>,
        low_pass_slope: EqSlopeDefinition,
        frequency_hz: f64,
    ) -> f32 {
        let input = sine(frequency_hz, 48_000, 48_000.0, 0.1, 0.0);
        let mut runtime = runtime(high_pass_hz, high_pass_slope, low_pass_hz, low_pass_slope);
        let mut buffer = input.clone();
        runtime
            .process_mono(
                EqSpans {
                    low_gain_db: span(0.0),
                    mid_gain_db: span(0.0),
                    high_gain_db: span(0.0),
                    low_q: span(std::f32::consts::FRAC_1_SQRT_2),
                    high_q: span(std::f32::consts::FRAC_1_SQRT_2),
                },
                &mut buffer,
            )
            .expect("EQ renders");
        20.0 * (rms(&buffer[24_000..]) / rms(&input[24_000..])).log10()
    }

    #[test]
    fn high_pass_and_low_pass_slopes_double_the_second_order_rolloff() {
        let high_pass_twelve = attenuation_db(
            Some(1_000.0),
            EqSlopeDefinition::Db12,
            None,
            EqSlopeDefinition::Db12,
            250.0,
        );
        let high_pass_twenty_four = attenuation_db(
            Some(1_000.0),
            EqSlopeDefinition::Db24,
            None,
            EqSlopeDefinition::Db12,
            250.0,
        );
        let low_pass_twelve = attenuation_db(
            None,
            EqSlopeDefinition::Db12,
            Some(500.0),
            EqSlopeDefinition::Db12,
            2_000.0,
        );
        let low_pass_twenty_four = attenuation_db(
            None,
            EqSlopeDefinition::Db12,
            Some(500.0),
            EqSlopeDefinition::Db24,
            2_000.0,
        );
        assert!(
            (high_pass_twelve + 24.0).abs() < 1.5,
            "12 dB high pass: {high_pass_twelve}"
        );
        assert!(
            (high_pass_twenty_four + 48.0).abs() < 3.0,
            "24 dB high pass: {high_pass_twenty_four}"
        );
        assert!(
            (low_pass_twelve + 24.0).abs() < 1.5,
            "12 dB low pass: {low_pass_twelve}"
        );
        assert!(
            (low_pass_twenty_four + 48.0).abs() < 3.0,
            "24 dB low pass: {low_pass_twenty_four}"
        );
    }

    #[test]
    fn shelf_q_changes_the_shelf_shape() {
        let input = sine(200.0, 16_384, 48_000.0, 0.1, 0.0);
        let mut low = input.clone();
        let mut high = input;
        let mut low_runtime = runtime(None, EqSlopeDefinition::Db12, None, EqSlopeDefinition::Db12);
        let mut high_runtime =
            runtime(None, EqSlopeDefinition::Db12, None, EqSlopeDefinition::Db12);
        low_runtime
            .process_mono(
                EqSpans {
                    low_gain_db: span(12.0),
                    mid_gain_db: span(0.0),
                    high_gain_db: span(0.0),
                    low_q: span(0.5),
                    high_q: span(std::f32::consts::FRAC_1_SQRT_2),
                },
                &mut low,
            )
            .expect("low Q renders");
        high_runtime
            .process_mono(
                EqSpans {
                    low_gain_db: span(12.0),
                    mid_gain_db: span(0.0),
                    high_gain_db: span(0.0),
                    low_q: span(4.0),
                    high_q: span(std::f32::consts::FRAC_1_SQRT_2),
                },
                &mut high,
            )
            .expect("high Q renders");
        let difference = low
            .iter()
            .zip(&high)
            .map(|(left, right)| (left - right).abs())
            .fold(0.0_f32, f32::max);
        assert!(difference > 1.0e-3, "shelf Q had no effect: {difference}");
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.21).sin() * 0.3)
            .collect();
        let low_gain = ValueSpan::linear(-12.0, 12.0);
        let mid_gain = ValueSpan::linear(6.0, -6.0);
        let high_gain = ValueSpan::linear(0.0, 12.0);
        let low_q = ValueSpan::linear(0.5, 4.0);
        let high_q = ValueSpan::linear(4.0, 0.5);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 32, 128],
            1.0e-5,
            |_| {
                runtime(
                    Some(200.0),
                    EqSlopeDefinition::Db24,
                    Some(12_000.0),
                    EqSlopeDefinition::Db24,
                )
            },
            |runtime, buffer, offset, frames| {
                let end = offset + buffer.len();
                runtime
                    .process_mono(
                        EqSpans {
                            low_gain_db: subspan(low_gain, offset, end, frames),
                            mid_gain_db: subspan(mid_gain, offset, end, frames),
                            high_gain_db: subspan(high_gain, offset, end, frames),
                            low_q: subspan(low_q, offset, end, frames),
                            high_q: subspan(high_q, offset, end, frames),
                        },
                        buffer,
                    )
                    .expect("EQ renders");
            },
            EqRuntime::reset,
        );
    }
}
