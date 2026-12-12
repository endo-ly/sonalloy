//! Sample-rate aware first-order DC blocking.

/// First-order high-pass filter that removes DC while preserving audio.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DcBlocker {
    r: f64,
    gain: f64,
    x1: f64,
    y1: f64,
}

impl DcBlocker {
    /// Create a blocker with the requested cutoff frequency in Hz.
    pub(crate) fn new(sample_rate: f64, cutoff_hz: f64) -> Self {
        let r = (-std::f64::consts::TAU * cutoff_hz / sample_rate).exp();
        Self {
            r,
            gain: 1.0_f64.midpoint(r),
            x1: 0.0,
            y1: 0.0,
        }
    }

    /// Clear the stored input and output history.
    pub(crate) fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    /// Filter one sample.
    #[inline]
    pub(crate) fn process(&mut self, input: f32) -> f32 {
        let x = f64::from(input);
        let y = self.gain * (x - self.x1) + self.r * self.y1;
        self.x1 = x;
        self.y1 = y;
        #[allow(clippy::cast_possible_truncation)]
        {
            y as f32
        }
    }

    /// Return the phase lead in radians of the blocker at `omega_rad`.
    pub(crate) fn phase_lead_rad(&self, omega_rad: f64) -> f64 {
        let (sin, cos) = omega_rad.sin_cos();
        let numerator = 0.5 * std::f64::consts::PI - 0.5 * omega_rad;
        numerator - (self.r * sin).atan2(1.0 - self.r * cos)
    }
}

/// First-order DC blocker applied to a stereo pair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StereoDcBlocker {
    left: DcBlocker,
    right: DcBlocker,
}

impl StereoDcBlocker {
    /// Create a stereo blocker with the requested cutoff frequency in Hz.
    pub(crate) fn new(sample_rate: f64, cutoff_hz: f64) -> Self {
        Self {
            left: DcBlocker::new(sample_rate, cutoff_hz),
            right: DcBlocker::new(sample_rate, cutoff_hz),
        }
    }

    /// Clear the stored history of both channels.
    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }

    /// Filter one stereo sample.
    #[inline]
    pub(crate) fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        (self.left.process(left), self.right.process(right))
    }
}

#[cfg(test)]
mod tests {
    use super::{DcBlocker, StereoDcBlocker};

    const SAMPLE_RATE: f64 = 48_000.0;

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    #[test]
    fn constant_input_decays_to_zero() {
        let mut blocker = DcBlocker::new(SAMPLE_RATE, 10.0);
        let mut output = vec![0.0; 48_000];
        for sample in &mut output {
            *sample = blocker.process(1.0);
        }
        assert!(output.iter().all(|sample| sample.is_finite()));
        assert!(output[24_000..].iter().all(|sample| sample.abs() < 1.0e-3));
    }

    #[test]
    fn audio_band_sine_passes_with_unity_gain() {
        let mut blocker = DcBlocker::new(SAMPLE_RATE, 10.0);
        let mut output = Vec::with_capacity(48_000);
        for index in 0..48_000 {
            #[allow(clippy::cast_precision_loss)]
            let phase = std::f32::consts::TAU * 1_000.0 * index as f32 / 48_000.0;
            output.push(blocker.process(phase.sin()));
        }
        let settled = &output[4_800..];
        assert!((rms(settled) - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.01);
    }

    #[test]
    fn phase_lead_matches_the_measured_delay() {
        let blocker = DcBlocker::new(SAMPLE_RATE, 10.0);
        let omega = std::f64::consts::TAU * 440.0 / SAMPLE_RATE;
        let predicted = blocker.phase_lead_rad(omega);
        assert!(predicted > 0.0);

        let mut runtime = DcBlocker::new(SAMPLE_RATE, 10.0);
        let mut output = vec![0.0; 48_000];
        for (index, sample) in output.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let phase = omega * index as f64;
            #[allow(clippy::cast_possible_truncation)]
            let input = phase.sin() as f32;
            *sample = runtime.process(input);
        }
        let lead = estimate_phase_lead(&output[4_800..], 440.0);
        assert!(
            (lead - predicted).abs() < 0.01,
            "lead {lead}, predicted {predicted}"
        );
    }

    fn estimate_phase_lead(samples: &[f32], frequency_hz: f64) -> f64 {
        let omega = std::f64::consts::TAU * frequency_hz / SAMPLE_RATE;
        let mut real = 0.0;
        let mut imaginary = 0.0;
        for (index, sample) in samples.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let phase = omega * (index + 4_800) as f64;
            real += f64::from(*sample) * phase.cos();
            imaginary -= f64::from(*sample) * phase.sin();
        }
        imaginary.atan2(real) + 0.5 * std::f64::consts::PI
    }

    #[test]
    fn global_dc_blocker_removes_dc_and_passes_audio_band() {
        let mut blocker = StereoDcBlocker::new(SAMPLE_RATE, 7.0);
        let mut dc_left = vec![0.0; 48_000];
        let mut dc_right = vec![0.0; 48_000];
        for (left, right) in dc_left.iter_mut().zip(&mut dc_right) {
            (*left, *right) = blocker.process(0.5, -0.25);
        }
        assert!(dc_left[24_000..].iter().all(|sample| sample.abs() < 1.0e-4));
        assert!(
            dc_right[24_000..]
                .iter()
                .all(|sample| sample.abs() < 1.0e-4)
        );

        let mut blocker = StereoDcBlocker::new(SAMPLE_RATE, 7.0);
        let mut output = vec![0.0; 48_000];
        for (index, sample) in output.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let phase = std::f32::consts::TAU * 1_000.0 * index as f32 / 48_000.0;
            let (left, _) = blocker.process(phase.sin(), phase.sin());
            *sample = left;
        }
        #[allow(clippy::cast_precision_loss)]
        let input_rms = std::f32::consts::FRAC_1_SQRT_2;
        let gain_db = 20.0 * (rms(&output[4_800..]) / input_rms).log10();
        assert!(gain_db.abs() < 0.02, "gain {gain_db} dB");
    }

    #[test]
    fn reset_reproduces_the_initial_sequence() {
        let mut blocker = DcBlocker::new(SAMPLE_RATE, 10.0);
        let first: Vec<f32> = (0..64).map(|_| blocker.process(1.0)).collect();
        blocker.reset();
        let second: Vec<f32> = (0..64).map(|_| blocker.process(1.0)).collect();
        assert_eq!(first, second);
    }
}
