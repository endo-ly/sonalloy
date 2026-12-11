use crate::process::{ProcessError, ProcessorFailureKind};

#[derive(Clone, Copy)]
pub(crate) struct BiquadCoefficients {
    pub(crate) b0: f32,
    pub(crate) b1: f32,
    pub(crate) b2: f32,
    pub(crate) a1: f32,
    pub(crate) a2: f32,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct BiquadState {
    z1: f32,
    z2: f32,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct OnePoleState {
    state: f32,
}

impl BiquadCoefficients {
    pub(crate) fn band_pass(
        sample_rate: f32,
        frequency: f32,
        bandwidth: f32,
    ) -> Result<Self, ProcessError> {
        let omega = std::f32::consts::TAU * frequency / sample_rate;
        let q = (frequency / bandwidth).clamp(0.1, 50.0);
        let alpha = omega.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        let coefficients = Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: -2.0 * omega.cos() / a0,
            a2: (1.0 - alpha) / a0,
        };
        if coefficients.is_finite() {
            Ok(coefficients)
        } else {
            Err(invalid_state())
        }
    }

    pub(crate) fn low_pass(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
    ) -> Result<Self, ProcessError> {
        let (_omega, cos_omega, alpha, a0) = biquad_terms(sample_rate, frequency_hz, q)?;
        let b0 = (1.0 - cos_omega) / (2.0 * a0);
        let coefficients = Self {
            b0,
            b1: (1.0 - cos_omega) / a0,
            b2: b0,
            a1: -2.0 * cos_omega / a0,
            a2: (1.0 - alpha) / a0,
        };
        if coefficients.is_finite() {
            Ok(coefficients)
        } else {
            Err(invalid_state())
        }
    }

    pub(crate) fn high_pass(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
    ) -> Result<Self, ProcessError> {
        let (_omega, cos_omega, alpha, a0) = biquad_terms(sample_rate, frequency_hz, q)?;
        let b0 = (1.0 + cos_omega) / (2.0 * a0);
        let coefficients = Self {
            b0,
            b1: -(1.0 + cos_omega) / a0,
            b2: b0,
            a1: -2.0 * cos_omega / a0,
            a2: (1.0 - alpha) / a0,
        };
        if coefficients.is_finite() {
            Ok(coefficients)
        } else {
            Err(invalid_state())
        }
    }

    pub(crate) fn is_finite(self) -> bool {
        [self.b0, self.b1, self.b2, self.a1, self.a2]
            .into_iter()
            .all(f32::is_finite)
    }
}

impl BiquadState {
    pub(crate) fn process(
        &mut self,
        coefficients: BiquadCoefficients,
        input: f32,
    ) -> Result<f32, ProcessError> {
        if !input.is_finite() || !self.z1.is_finite() || !self.z2.is_finite() {
            return Err(non_finite());
        }
        let output = coefficients.b0 * input + self.z1;
        self.z1 = flush_denormal(coefficients.b1 * input - coefficients.a1 * output + self.z2);
        self.z2 = flush_denormal(coefficients.b2 * input - coefficients.a2 * output);
        if output.is_finite() && self.z1.is_finite() && self.z2.is_finite() {
            Ok(output)
        } else {
            Err(non_finite())
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

impl OnePoleState {
    pub(crate) fn process_lp(&mut self, input: f32, alpha: f32) -> f32 {
        let state = flush_denormal(self.state + alpha * (input - self.state));
        self.state = state;
        state
    }

    pub(crate) fn process_hp(&mut self, input: f32, alpha: f32) -> f32 {
        input - self.process_lp(input, alpha)
    }

    pub(crate) fn reset(&mut self) {
        self.state = 0.0;
    }
}

pub(crate) fn one_pole_coeff(cutoff_hz: f32, sample_rate: f32) -> f32 {
    let cutoff = cutoff_hz.clamp(1.0, sample_rate * 0.45);
    1.0 - (-std::f32::consts::TAU * cutoff / sample_rate).exp()
}

pub(crate) fn flush_denormal(value: f32) -> f32 {
    if value.abs() < f32::MIN_POSITIVE {
        0.0
    } else {
        value
    }
}

fn biquad_terms(
    sample_rate: f32,
    frequency_hz: f32,
    q: f32,
) -> Result<(f32, f32, f32, f32), ProcessError> {
    if !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !frequency_hz.is_finite()
        || !q.is_finite()
        || q <= 0.0
    {
        return Err(invalid_state());
    }
    let omega = std::f32::consts::TAU * frequency_hz.clamp(10.0, sample_rate * 0.45) / sample_rate;
    let cos_omega = omega.cos();
    let alpha = omega.sin() / (2.0 * q);
    Ok((omega, cos_omega, alpha, 1.0 + alpha))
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
    use super::{BiquadCoefficients, BiquadState, OnePoleState, flush_denormal, one_pole_coeff};

    const SAMPLE_RATE: f32 = 48_000.0;

    fn render(coefficients: BiquadCoefficients, frequency: f32, frames: usize) -> (f32, f32) {
        let mut state = BiquadState::default();
        let mut input_energy = 0.0;
        let mut output_energy = 0.0;
        for index in 0..frames {
            #[allow(clippy::cast_precision_loss)]
            let phase = std::f32::consts::TAU * frequency * index as f32 / SAMPLE_RATE;
            let input = phase.sin();
            let output = state
                .process(coefficients, input)
                .expect("biquad processes");
            if index >= frames / 2 {
                input_energy += input * input;
                output_energy += output * output;
            }
        }
        (input_energy, output_energy)
    }

    #[test]
    fn low_pass_passes_dc_and_high_pass_blocks_it() {
        let low =
            BiquadCoefficients::low_pass(SAMPLE_RATE, 1_000.0, std::f32::consts::FRAC_1_SQRT_2)
                .expect("low-pass coefficients");
        let high =
            BiquadCoefficients::high_pass(SAMPLE_RATE, 1_000.0, std::f32::consts::FRAC_1_SQRT_2)
                .expect("high-pass coefficients");
        let mut low_state = BiquadState::default();
        let mut high_state = BiquadState::default();
        let mut low_output = 0.0;
        let mut high_output = 0.0;
        for _ in 0..4_800 {
            low_output = low_state.process(low, 1.0).expect("low-pass processes");
            high_output = high_state.process(high, 1.0).expect("high-pass processes");
        }
        assert!((low_output - 1.0).abs() < 1.0e-3);
        assert!(high_output.abs() < 1.0e-3);
    }

    #[test]
    fn low_pass_reaches_minus_three_decibels_at_cutoff() {
        let coefficients =
            BiquadCoefficients::low_pass(SAMPLE_RATE, 1_000.0, std::f32::consts::FRAC_1_SQRT_2)
                .expect("low-pass coefficients");
        let (input_energy, output_energy) = render(coefficients, 1_000.0, 48_000);
        let gain_db = 10.0 * (output_energy / input_energy).log10();
        assert!((gain_db + 3.010_3).abs() < 0.1, "gain={gain_db} dB");
    }

    #[test]
    fn one_pole_high_pass_uses_the_low_pass_state() {
        let alpha = one_pole_coeff(100.0, SAMPLE_RATE);
        let mut state = OnePoleState::default();
        let mut output = 0.0;
        for _ in 0..48_000 {
            output = state.process_hp(1.0, alpha);
        }
        assert!(output.abs() < 1.0e-3);

        state.reset();
        assert_eq!(state.process_lp(1.0, alpha), alpha);
    }

    #[test]
    fn flush_denormal_zeroes_subnormal_values_only() {
        assert_eq!(flush_denormal(f32::MIN_POSITIVE / 2.0), 0.0);
        assert_eq!(flush_denormal(1.0e-3), 1.0e-3);
        assert_eq!(flush_denormal(-1.0), -1.0);
    }
}
