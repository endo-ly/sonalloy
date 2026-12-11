use crate::compiler::{CompiledEqProcessor, GeneratorOutputMode};
use crate::definition::EqSlopeDefinition;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::ValueSpan;
use super::biquad::{BiquadCoefficients, BiquadState};

const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;
const CASCADE_Q: [f32; 2] = [0.541_196_1, 1.306_562_9];

struct FilterSection {
    coefficients: [SvfCoefficients; 2],
    stages: usize,
}

impl FilterSection {
    fn new(sample_rate: f32, mode: SvfMode, cutoff_hz: f32, slope: EqSlopeDefinition) -> Self {
        let (coefficients, stages) = match slope {
            EqSlopeDefinition::Db12 => (
                [
                    SvfCoefficients::compute(
                        f64::from(sample_rate),
                        mode,
                        cutoff_hz,
                        BUTTERWORTH_Q,
                        0.0,
                    ),
                    SvfCoefficients::compute(
                        f64::from(sample_rate),
                        mode,
                        cutoff_hz,
                        BUTTERWORTH_Q,
                        0.0,
                    ),
                ],
                1,
            ),
            EqSlopeDefinition::Db24 => (
                [
                    SvfCoefficients::compute(
                        f64::from(sample_rate),
                        mode,
                        cutoff_hz,
                        CASCADE_Q[0],
                        0.0,
                    ),
                    SvfCoefficients::compute(
                        f64::from(sample_rate),
                        mode,
                        cutoff_hz,
                        CASCADE_Q[1],
                        0.0,
                    ),
                ],
                2,
            ),
        };
        Self {
            coefficients,
            stages,
        }
    }

    fn process(&self, states: &mut [SvfFilter; 2], input: f32) -> f32 {
        let mut value = input;
        for (stage, state) in states.iter_mut().enumerate().take(self.stages) {
            value = state.process_with_coeffs(value, &self.coefficients[stage]);
        }
        value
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
}

#[derive(Clone, Copy)]
struct BandCoefficients {
    low: BiquadCoefficients,
    mid: BiquadCoefficients,
    high: BiquadCoefficients,
}

pub(crate) struct EqRuntime {
    sample_rate: f32,
    low_frequency_hz: f32,
    mid_frequency_hz: f32,
    mid_q: f32,
    high_frequency_hz: f32,
    high_pass: Option<FilterSection>,
    low_pass: Option<FilterSection>,
    left: EqChannel,
    right: Option<EqChannel>,
}

impl EqRuntime {
    pub(crate) fn new(
        compiled: &CompiledEqProcessor,
        sample_rate: f32,
        output_mode: GeneratorOutputMode,
    ) -> Result<Self, ProcessError> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(invalid_state());
        }
        let high_pass = compiled.high_pass_hz.map(|cutoff_hz| {
            FilterSection::new(
                sample_rate,
                SvfMode::HighPass,
                cutoff_hz,
                compiled.high_pass_slope,
            )
        });
        let low_pass = compiled.low_pass_hz.map(|cutoff_hz| {
            FilterSection::new(
                sample_rate,
                SvfMode::LowPass,
                cutoff_hz,
                compiled.low_pass_slope,
            )
        });
        Ok(Self {
            sample_rate,
            low_frequency_hz: compiled.low_frequency_hz,
            mid_frequency_hz: compiled.mid_frequency_hz,
            mid_q: compiled.mid_q,
            high_frequency_hz: compiled.high_frequency_hz,
            high_pass,
            low_pass,
            left: EqChannel::new(),
            right: matches!(output_mode, GeneratorOutputMode::Stereo).then(EqChannel::new),
        })
    }

    pub(crate) fn process_mono(
        &mut self,
        low_gain_db: ValueSpan,
        mid_gain_db: ValueSpan,
        high_gain_db: ValueSpan,
        low_q: ValueSpan,
        high_q: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let frames = buffer.len();
        let constant =
            self.constant_coefficients(low_gain_db, mid_gain_db, high_gain_db, low_q, high_q)?;
        for (index, sample) in buffer.iter_mut().enumerate() {
            let coefficients = match constant {
                Some(coefficients) => coefficients,
                None => self.coefficients(
                    low_gain_db.value_at(index, frames),
                    mid_gain_db.value_at(index, frames),
                    high_gain_db.value_at(index, frames),
                    low_q.value_at(index, frames),
                    high_q.value_at(index, frames),
                )?,
            };
            *sample = self.process_sample(*sample, coefficients, false)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_stereo(
        &mut self,
        low_gain_db: ValueSpan,
        mid_gain_db: ValueSpan,
        high_gain_db: ValueSpan,
        low_q: ValueSpan,
        high_q: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let frames = left.len();
        let constant =
            self.constant_coefficients(low_gain_db, mid_gain_db, high_gain_db, low_q, high_q)?;
        for index in 0..frames {
            let coefficients = match constant {
                Some(coefficients) => coefficients,
                None => self.coefficients(
                    low_gain_db.value_at(index, frames),
                    mid_gain_db.value_at(index, frames),
                    high_gain_db.value_at(index, frames),
                    low_q.value_at(index, frames),
                    high_q.value_at(index, frames),
                )?,
            };
            left[index] = self.process_sample(left[index], coefficients, false)?;
            right[index] = self.process_sample(right[index], coefficients, true)?;
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        if let Some(right) = &mut self.right {
            right.reset();
        }
    }

    fn process_sample(
        &mut self,
        input: f32,
        coefficients: BandCoefficients,
        right_channel: bool,
    ) -> Result<f32, ProcessError> {
        let channel = if right_channel {
            self.right.as_mut().ok_or_else(invalid_state)?
        } else {
            &mut self.left
        };
        let mut value = input;
        if let Some(section) = &self.high_pass {
            value = section.process(&mut channel.high_pass, value);
        }
        value = channel.low.process(coefficients.low, value)?;
        value = channel.mid.process(coefficients.mid, value)?;
        value = channel.high.process(coefficients.high, value)?;
        if let Some(section) = &self.low_pass {
            value = section.process(&mut channel.low_pass, value);
        }
        if value.is_finite() {
            Ok(value)
        } else {
            Err(non_finite())
        }
    }

    fn constant_coefficients(
        &self,
        low_gain_db: ValueSpan,
        mid_gain_db: ValueSpan,
        high_gain_db: ValueSpan,
        low_q: ValueSpan,
        high_q: ValueSpan,
    ) -> Result<Option<BandCoefficients>, ProcessError> {
        if low_gain_db.is_constant()
            && mid_gain_db.is_constant()
            && high_gain_db.is_constant()
            && low_q.is_constant()
            && high_q.is_constant()
        {
            self.coefficients(
                low_gain_db.start,
                mid_gain_db.start,
                high_gain_db.start,
                low_q.start,
                high_q.start,
            )
            .map(Some)
        } else {
            Ok(None)
        }
    }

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
    use super::EqRuntime;
    use crate::compiler::{CompiledEqParameters, CompiledEqProcessor, GeneratorOutputMode};
    use crate::definition::EqSlopeDefinition;
    use crate::parameter::ParameterHandle;
    use crate::runtime::modulation::ValueSpan;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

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
        .expect("EQ prepares")
    }

    fn sine(frequency_hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
                #[allow(clippy::cast_possible_truncation)]
                {
                    0.1 * phase.sin() as f32
                }
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    fn attenuation_db(
        high_pass_hz: Option<f32>,
        high_pass_slope: EqSlopeDefinition,
        low_pass_hz: Option<f32>,
        low_pass_slope: EqSlopeDefinition,
        frequency_hz: f64,
    ) -> f32 {
        let input = sine(frequency_hz, 48_000);
        let mut runtime = runtime(high_pass_hz, high_pass_slope, low_pass_hz, low_pass_slope);
        let mut buffer = input.clone();
        runtime
            .process_mono(
                span(0.0),
                span(0.0),
                span(0.0),
                span(std::f32::consts::FRAC_1_SQRT_2),
                span(std::f32::consts::FRAC_1_SQRT_2),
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
        let input = sine(200.0, 16_384);
        let mut low = input.clone();
        let mut high = input;
        let mut low_runtime = runtime(None, EqSlopeDefinition::Db12, None, EqSlopeDefinition::Db12);
        let mut high_runtime =
            runtime(None, EqSlopeDefinition::Db12, None, EqSlopeDefinition::Db12);
        low_runtime
            .process_mono(
                span(12.0),
                span(0.0),
                span(0.0),
                span(0.5),
                span(std::f32::consts::FRAC_1_SQRT_2),
                &mut low,
            )
            .expect("low Q renders");
        high_runtime
            .process_mono(
                span(12.0),
                span(0.0),
                span(0.0),
                span(4.0),
                span(std::f32::consts::FRAC_1_SQRT_2),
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
        let frames = input.len();

        let mut whole = input.clone();
        let mut whole_runtime = runtime(
            Some(200.0),
            EqSlopeDefinition::Db24,
            Some(12_000.0),
            EqSlopeDefinition::Db24,
        );
        whole_runtime
            .process_mono(low_gain, mid_gain, high_gain, low_q, high_q, &mut whole)
            .expect("whole block renders");

        for block_size in [1_usize, 16, 32, 128] {
            let mut split = input.clone();
            let mut split_runtime = runtime(
                Some(200.0),
                EqSlopeDefinition::Db24,
                Some(12_000.0),
                EqSlopeDefinition::Db24,
            );
            let mut offset = 0;
            while offset < frames {
                let end = (offset + block_size).min(frames);
                split_runtime
                    .process_mono(
                        subspan(low_gain, offset, end, frames),
                        subspan(mid_gain, offset, end, frames),
                        subspan(high_gain, offset, end, frames),
                        subspan(low_q, offset, end, frames),
                        subspan(high_q, offset, end, frames),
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
            .process_mono(low_gain, mid_gain, high_gain, low_q, high_q, &mut repeated)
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
