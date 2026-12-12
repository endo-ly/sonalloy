//! Cytomic trapezoidal-integrated state-variable filter.

const MIN_CUTOFF_HZ: f64 = 10.0;
const MAX_CUTOFF_RATIO: f64 = 0.49;
const MIN_Q: f64 = 0.1;

/// Output selected from the state-variable filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SvfMode {
    /// Low-pass output.
    LowPass,
    /// High-pass output.
    HighPass,
    /// Band-pass output with unity peak gain.
    BandPass,
    /// Notch output.
    Notch,
    /// Peaking equalizer band.
    Peak,
}

/// Coefficients shared by every channel that uses the same cutoff and resonance.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct SvfCoefficients {
    a1: f64,
    a2: f64,
    a3: f64,
    m0: f64,
    m1: f64,
    m2: f64,
}

impl SvfCoefficients {
    /// Compute the trapezoidal coefficients for one mode and parameter set.
    ///
    /// `gain_db` is only used by the peaking and shelving modes.
    pub(crate) fn compute(
        sample_rate: f64,
        mode: SvfMode,
        cutoff_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Self {
        let max_cutoff = MAX_CUTOFF_RATIO * sample_rate;
        let cutoff = f64::from(cutoff_hz).clamp(MIN_CUTOFF_HZ.min(max_cutoff), max_cutoff);
        let q = f64::from(q).max(MIN_Q);
        let amplitude = 10.0_f64.powf(f64::from(gain_db) / 40.0);
        let g = (std::f64::consts::PI * cutoff / sample_rate).tan();
        let mut k = 1.0 / q;
        let (m0, m1, m2) = match mode {
            SvfMode::LowPass => (0.0, 0.0, 1.0),
            SvfMode::HighPass => (1.0, -k, -1.0),
            SvfMode::BandPass => (0.0, k, 0.0),
            SvfMode::Notch => (1.0, -k, 0.0),
            SvfMode::Peak => {
                k = 1.0 / (q * amplitude);
                (1.0, k * (amplitude * amplitude - 1.0), 0.0)
            }
        };
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self {
            a1,
            a2,
            a3,
            m0,
            m1,
            m2,
        }
    }
}

/// Integrator state for one SVF channel.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SvfFilter {
    ic1eq: f64,
    ic2eq: f64,
}

impl SvfFilter {
    /// Clear the integrator state.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Process one sample with externally shared coefficients.
    #[inline]
    pub(crate) fn process_with_coeffs(&mut self, input: f32, coeffs: &SvfCoefficients) -> f32 {
        let x = f64::from(input);
        let v3 = x - self.ic2eq;
        let v1 = coeffs.a1 * self.ic1eq + coeffs.a2 * v3;
        let v2 = self.ic2eq + coeffs.a2 * self.ic1eq + coeffs.a3 * v3;
        self.ic1eq = 2.0 * v1 - self.ic1eq;
        self.ic2eq = 2.0 * v2 - self.ic2eq;
        let output = coeffs.m0 * x + coeffs.m1 * v1 + coeffs.m2 * v2;
        #[allow(clippy::cast_possible_truncation)]
        {
            output as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SvfCoefficients, SvfFilter, SvfMode};

    const SAMPLE_RATE: f64 = 48_000.0;
    const FRAMES: usize = 48_000;

    fn sine(frequency_hz: f64) -> Vec<f32> {
        (0..FRAMES)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / SAMPLE_RATE;
                #[allow(clippy::cast_possible_truncation)]
                {
                    phase.sin() as f32
                }
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    fn measured_gain(
        mode: SvfMode,
        cutoff_hz: f32,
        q: f32,
        gain_db: f32,
        frequency_hz: f64,
    ) -> f32 {
        let input = sine(frequency_hz);
        let coefficients = SvfCoefficients::compute(SAMPLE_RATE, mode, cutoff_hz, q, gain_db);
        let mut filter = SvfFilter::default();
        let output: Vec<f32> = input
            .iter()
            .map(|sample| filter.process_with_coeffs(*sample, &coefficients))
            .collect();
        assert!(output.iter().all(|sample| sample.is_finite()));
        rms(&output[4_800..]) / rms(&input[4_800..])
    }

    #[test]
    fn equalizer_modes_reach_their_target_gain() {
        let gain_db = 6.0_f32;
        let target = crate::runtime::dsp::db_to_linear(gain_db);
        let peak = measured_gain(SvfMode::Peak, 1_000.0, 1.0, gain_db, 1_000.0);
        assert!(
            (peak / target - 1.0).abs() < 0.005,
            "peak gain {peak}, target {target}"
        );
    }

    #[test]
    fn each_mode_meets_its_corner_response() {
        let cutoff = 1_000.0_f32;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let low_pass = measured_gain(SvfMode::LowPass, cutoff, q, 0.0, 1_000.0);
        let high_pass = measured_gain(SvfMode::HighPass, cutoff, q, 0.0, 1_000.0);
        let band_pass = measured_gain(SvfMode::BandPass, cutoff, q, 0.0, 1_000.0);
        let notch = measured_gain(SvfMode::Notch, cutoff, q, 0.0, 1_000.0);

        let corner = std::f32::consts::FRAC_1_SQRT_2;
        assert!((low_pass - corner).abs() < 0.004, "low pass {low_pass}");
        assert!((high_pass - corner).abs() < 0.004, "high pass {high_pass}");
        assert!((band_pass - 1.0).abs() < 0.006, "band pass {band_pass}");
        assert!(notch < 0.01, "notch {notch}");
    }

    #[test]
    fn per_sample_cutoff_and_resonance_changes_stay_finite() {
        let mut filter = SvfFilter::default();
        let input = sine(440.0);
        let mut maximum = 0.0_f32;
        for (index, sample) in input.iter().enumerate() {
            let cutoff = if index % 2 == 0 { 20.0 } else { 18_000.0 };
            let q = if index % 4 < 2 { 0.707 } else { 40.0 };
            let coefficients =
                SvfCoefficients::compute(SAMPLE_RATE, SvfMode::LowPass, cutoff, q, 0.0);
            let output = filter.process_with_coeffs(*sample, &coefficients);
            assert!(output.is_finite());
            maximum = maximum.max(output.abs());
        }
        assert!(maximum < 16.0, "maximum {maximum}");
    }

    #[test]
    fn reset_reproduces_the_initial_output() {
        let input = sine(500.0);
        let coefficients =
            SvfCoefficients::compute(SAMPLE_RATE, SvfMode::HighPass, 900.0, 1.5, 0.0);
        let mut filter = SvfFilter::default();
        let first: Vec<f32> = input
            .iter()
            .map(|sample| filter.process_with_coeffs(*sample, &coefficients))
            .collect();
        filter.reset();
        let second: Vec<f32> = input
            .iter()
            .map(|sample| filter.process_with_coeffs(*sample, &coefficients))
            .collect();
        assert_eq!(first, second);
    }
}
