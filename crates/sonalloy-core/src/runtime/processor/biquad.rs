use crate::process::{ProcessError, ProcessorFailureKind};

/// Second-order filter coefficients in single precision.
#[derive(Clone, Copy)]
pub(crate) struct BiquadCoefficients {
    pub(crate) b0: f32,
    pub(crate) b1: f32,
    pub(crate) b2: f32,
    pub(crate) a1: f32,
    pub(crate) a2: f32,
}

/// Transposed direct form II state for one biquad.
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
        coefficients.validate()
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
        coefficients.validate()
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
        coefficients.validate()
    }

    /// Vicanek (2016) matched peaking filter.
    pub(crate) fn matched_peaking(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Result<Self, ProcessError> {
        let parameters = MatchedParameters::new(sample_rate, frequency_hz, q, gain_db)?;
        if parameters.gain_db.abs() < 1.0e-6 {
            return Ok(passthrough());
        }
        let gain = parameters.absolute_gain();
        let poles = poles(parameters.omega, 1.0 / (2.0 * parameters.q * gain.sqrt()));
        let phi = basis(parameters.omega);
        let a0 = squared_dc(poles);
        let a1 = squared_nyquist(poles);
        let a2 = -4.0 * poles.a2;
        let center_response = a0 * phi[0] + a1 * phi[1] + a2 * phi[2];
        let ratio = parameters.peaking_nyquist_ratio(gain);
        let numerator = matched_numerator(a0, a1 * ratio, gain * gain * center_response, phi);
        finish(numerator, poles, parameters.is_boost())
    }

    /// Vicanek (2016) matched high-shelf filter.
    pub(crate) fn matched_high_shelf(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Result<Self, ProcessError> {
        let parameters = MatchedParameters::new(sample_rate, frequency_hz, q, gain_db)?;
        if parameters.gain_db.abs() < 1.0e-6 {
            return Ok(passthrough());
        }
        let gain = parameters.absolute_gain();
        let amplitude = gain.sqrt();
        let poles = poles(
            parameters.omega * amplitude.sqrt(),
            1.0 / (2.0 * parameters.q),
        );
        let phi = basis(parameters.omega);
        let a0 = squared_dc(poles);
        let a1 = squared_nyquist(poles);
        let a2 = -4.0 * poles.a2;
        let center_response = a0 * phi[0] + a1 * phi[1] + a2 * phi[2];
        let ratio = parameters.shelf_nyquist_ratio(amplitude);
        let numerator = matched_numerator(a0, a1 * ratio, gain * center_response, phi);
        finish(numerator, poles, parameters.is_boost())
    }

    /// Vicanek (2016) matched low-shelf filter.
    pub(crate) fn matched_low_shelf(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Result<Self, ProcessError> {
        let parameters = MatchedParameters::new(sample_rate, frequency_hz, q, gain_db)?;
        if parameters.gain_db.abs() < 1.0e-6 {
            return Ok(passthrough());
        }
        let gain = parameters.absolute_gain();
        let amplitude = gain.sqrt();
        let poles = poles(
            parameters.omega / amplitude.sqrt(),
            1.0 / (2.0 * parameters.q),
        );
        let phi = basis(parameters.omega);
        let a0 = squared_dc(poles);
        let a1 = squared_nyquist(poles);
        let a2 = -4.0 * poles.a2;
        let center_response = a0 * phi[0] + a1 * phi[1] + a2 * phi[2];
        let ratio = parameters.shelf_nyquist_ratio(amplitude);
        let numerator =
            matched_numerator(a0 * gain * gain, a1 * ratio, gain * center_response, phi);
        finish(numerator, poles, parameters.is_boost())
    }

    pub(crate) fn is_finite(self) -> bool {
        [self.b0, self.b1, self.b2, self.a1, self.a2]
            .into_iter()
            .all(f32::is_finite)
    }

    fn validate(self) -> Result<Self, ProcessError> {
        if self.is_finite() {
            Ok(self)
        } else {
            Err(invalid_state())
        }
    }

    fn dual(self) -> Self {
        Self {
            b0: 1.0 / self.b0,
            b1: self.a1 / self.b0,
            b2: self.a2 / self.b0,
            a1: self.b1 / self.b0,
            a2: self.b2 / self.b0,
        }
    }
}

struct MatchedParameters {
    omega: f64,
    q: f64,
    gain_db: f64,
}

impl MatchedParameters {
    fn new(
        sample_rate: f32,
        frequency_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Result<Self, ProcessError> {
        if !sample_rate.is_finite()
            || !frequency_hz.is_finite()
            || !q.is_finite()
            || !gain_db.is_finite()
            || sample_rate <= 0.0
            || frequency_hz <= 0.0
            || frequency_hz >= sample_rate * 0.5
            || q <= 0.0
        {
            return Err(invalid_state());
        }
        Ok(Self {
            omega: std::f64::consts::TAU * f64::from(frequency_hz) / f64::from(sample_rate),
            q: f64::from(q),
            gain_db: f64::from(gain_db),
        })
    }

    fn is_boost(&self) -> bool {
        self.gain_db > 0.0
    }

    fn absolute_gain(&self) -> f64 {
        10.0_f64.powf(self.gain_db.abs() / 20.0)
    }

    fn peaking_nyquist_ratio(&self, gain: f64) -> f64 {
        let nyquist = std::f64::consts::PI / self.omega;
        let squared = nyquist * nyquist;
        let q_squared = self.q * self.q;
        ((1.0 - squared).powi(2) + (gain / q_squared) * squared)
            / ((1.0 - squared).powi(2) + (1.0 / (gain * q_squared)) * squared)
    }

    fn shelf_nyquist_ratio(&self, amplitude: f64) -> f64 {
        let nyquist = std::f64::consts::PI / self.omega;
        let squared = nyquist * nyquist;
        let boosted = amplitude * amplitude;
        let numerator = (amplitude - boosted * squared).powi(2)
            + (amplitude.powf(1.5) * nyquist / self.q).powi(2);
        let denominator =
            (amplitude - squared).powi(2) + (amplitude.sqrt() * nyquist / self.q).powi(2);
        numerator / denominator
    }
}

#[derive(Clone, Copy)]
struct Poles {
    a1: f64,
    a2: f64,
}

fn poles(omega: f64, zeta: f64) -> Poles {
    let damping = zeta * omega;
    let a2 = (-2.0 * damping).exp();
    let a1 = if zeta <= 1.0 {
        -2.0 * (-damping).exp() * (omega * (1.0 - zeta * zeta).sqrt()).cos()
    } else {
        -2.0 * (-damping).exp() * (omega * (zeta * zeta - 1.0).sqrt()).cosh()
    };
    Poles { a1, a2 }
}

fn basis(omega: f64) -> [f64; 3] {
    let half = 0.5 * omega;
    let cosine_squared = half.cos().powi(2);
    let sine_squared = half.sin().powi(2);
    [
        cosine_squared,
        sine_squared,
        4.0 * cosine_squared * sine_squared,
    ]
}

fn squared_dc(poles: Poles) -> f64 {
    (1.0 + poles.a1 + poles.a2).powi(2)
}

fn squared_nyquist(poles: Poles) -> f64 {
    (1.0 - poles.a1 + poles.a2).powi(2)
}

#[derive(Clone, Copy)]
struct Numerator {
    b0: f64,
    b1: f64,
    b2: f64,
}

fn matched_numerator(b0: f64, b1: f64, center_target: f64, phi: [f64; 3]) -> Numerator {
    let mut b2 = (center_target - b0 * phi[0] - b1 * phi[1]) / phi[2];
    let root_b0 = b0.sqrt();
    let root_b1 = b1.sqrt();
    let sum = f64::midpoint(root_b0, root_b1);
    let b1 = 0.5 * (root_b0 - root_b1);
    // Near the Nyquist limit the DC, center, and Nyquist targets can be mutually
    // unreachable for a minimum-phase numerator. Relax the center target to the
    // nearest feasible polynomial so the filter keeps its DC and Nyquist gains and
    // stays strictly stable.
    let discriminant = sum * sum + b2;
    if discriminant <= 0.0 {
        b2 = -sum * sum + 1.0e-6 * sum * sum;
    }
    let b0 = f64::midpoint(sum, (sum * sum + b2).sqrt());
    Numerator {
        b0,
        b1,
        b2: sum - b0,
    }
}

fn finish(
    numerator: Numerator,
    poles: Poles,
    boost: bool,
) -> Result<BiquadCoefficients, ProcessError> {
    #[allow(clippy::cast_possible_truncation)]
    let coefficients = BiquadCoefficients {
        b0: numerator.b0 as f32,
        b1: numerator.b1 as f32,
        b2: numerator.b2 as f32,
        a1: poles.a1 as f32,
        a2: poles.a2 as f32,
    };
    if boost {
        coefficients.validate()
    } else {
        coefficients.dual().validate()
    }
}

fn passthrough() -> BiquadCoefficients {
    BiquadCoefficients {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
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
    use super::BiquadCoefficients;

    const SAMPLE_RATE: f32 = 44_100.0;

    fn magnitude(coefficients: BiquadCoefficients, omega: f64) -> f64 {
        let (sin, cos) = omega.sin_cos();
        let (sin_double, cos_double) = (2.0 * omega).sin_cos();
        let numerator_real = f64::from(coefficients.b0)
            + f64::from(coefficients.b1) * cos
            + f64::from(coefficients.b2) * cos_double;
        let numerator_imaginary =
            -f64::from(coefficients.b1) * sin - f64::from(coefficients.b2) * sin_double;
        let denominator_real =
            1.0 + f64::from(coefficients.a1) * cos + f64::from(coefficients.a2) * cos_double;
        let denominator_imaginary =
            -f64::from(coefficients.a1) * sin - f64::from(coefficients.a2) * sin_double;
        numerator_real.hypot(numerator_imaginary) / denominator_real.hypot(denominator_imaginary)
    }

    fn decibels(value: f64) -> f64 {
        20.0 * value.log10()
    }

    fn analog_high_shelf_nyquist_gain(frequency_hz: f32, q: f32, gain_db: f32) -> f64 {
        let gain = 10.0_f64.powf(f64::from(gain_db) / 20.0);
        let amplitude = gain.sqrt();
        let omega = std::f64::consts::TAU * f64::from(frequency_hz) / f64::from(SAMPLE_RATE);
        let nyquist = std::f64::consts::PI / omega;
        let squared = nyquist * nyquist;
        let numerator = (amplitude - amplitude * amplitude * squared).powi(2)
            + (amplitude.powf(1.5) * nyquist / f64::from(q)).powi(2);
        let denominator =
            (amplitude - squared).powi(2) + (amplitude.sqrt() * nyquist / f64::from(q)).powi(2);
        (numerator / denominator).sqrt()
    }

    #[test]
    fn matched_designs_reach_their_center_and_edge_targets() {
        let gain_db = 12.0_f32;
        let target = 10.0_f64.powf(f64::from(gain_db) / 20.0);
        let q = std::f32::consts::FRAC_1_SQRT_2;

        let peak = BiquadCoefficients::matched_peaking(SAMPLE_RATE, 16_000.0, q, gain_db)
            .expect("matched peaking");
        let peak_gain = magnitude(
            peak,
            std::f64::consts::TAU * 16_000.0 / f64::from(SAMPLE_RATE),
        );
        assert!(
            decibels(peak_gain / target).abs() < 0.05,
            "peak error {} dB",
            decibels(peak_gain / target)
        );

        let high_shelf = BiquadCoefficients::matched_high_shelf(SAMPLE_RATE, 16_000.0, q, gain_db)
            .expect("matched high shelf");
        let nyquist_target = analog_high_shelf_nyquist_gain(16_000.0, q, gain_db);
        let nyquist_gain = magnitude(high_shelf, std::f64::consts::PI);
        let nyquist_error = decibels(nyquist_gain / nyquist_target);
        assert!(
            nyquist_error.abs() < 0.2,
            "high shelf Nyquist error {nyquist_error} dB"
        );

        let feasible_high_shelf =
            BiquadCoefficients::matched_high_shelf(SAMPLE_RATE, 4_000.0, q, gain_db)
                .expect("matched high shelf");
        let center_gain = magnitude(
            feasible_high_shelf,
            std::f64::consts::TAU * 4_000.0 / f64::from(SAMPLE_RATE),
        );
        let center_error = decibels(center_gain / target.sqrt());
        assert!(
            center_error.abs() < 0.2,
            "high shelf center error {center_error} dB"
        );

        let low_shelf = BiquadCoefficients::matched_low_shelf(SAMPLE_RATE, 100.0, q, gain_db)
            .expect("matched low shelf");
        let dc_error = decibels(magnitude(low_shelf, 0.0) / target);
        assert!(dc_error.abs() < 0.2, "low shelf DC error {dc_error} dB");
    }

    #[test]
    fn matched_cut_inverts_the_boost() {
        let gain_db = 12.0_f32;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        for frequency_hz in [1_000.0_f32, 4_000.0] {
            let boost = BiquadCoefficients::matched_peaking(SAMPLE_RATE, frequency_hz, q, gain_db)
                .expect("boost coefficients");
            let cut = BiquadCoefficients::matched_peaking(SAMPLE_RATE, frequency_hz, q, -gain_db)
                .expect("cut coefficients");
            for probe_hz in [100.0_f64, 1_000.0, 4_000.0, 16_000.0] {
                let omega = std::f64::consts::TAU * probe_hz / f64::from(SAMPLE_RATE);
                let error_db = decibels(magnitude(boost, omega) * magnitude(cut, omega));
                assert!(
                    error_db.abs() < 1.0e-4,
                    "peak {frequency_hz} Hz at {probe_hz} Hz: {error_db} dB"
                );
            }
        }
        let shelf_boost = BiquadCoefficients::matched_high_shelf(SAMPLE_RATE, 4_000.0, q, gain_db)
            .expect("shelf boost");
        let shelf_cut = BiquadCoefficients::matched_high_shelf(SAMPLE_RATE, 4_000.0, q, -gain_db)
            .expect("shelf cut");
        for probe_hz in [100.0_f64, 1_000.0, 4_000.0, 16_000.0] {
            let omega = std::f64::consts::TAU * probe_hz / f64::from(SAMPLE_RATE);
            let error_db = decibels(magnitude(shelf_boost, omega) * magnitude(shelf_cut, omega));
            assert!(
                error_db.abs() < 1.0e-4,
                "shelf at {probe_hz} Hz: {error_db} dB"
            );
        }
    }
}

#[cfg(test)]
mod basic_filter_tests {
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
