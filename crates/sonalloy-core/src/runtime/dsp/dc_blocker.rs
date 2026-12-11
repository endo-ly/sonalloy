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
}

#[cfg(test)]
mod tests {
    use super::DcBlocker;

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
    fn reset_reproduces_the_initial_sequence() {
        let mut blocker = DcBlocker::new(SAMPLE_RATE, 10.0);
        let first: Vec<f32> = (0..64).map(|_| blocker.process(1.0)).collect();
        blocker.reset();
        let second: Vec<f32> = (0..64).map(|_| blocker.process(1.0)).collect();
        assert_eq!(first, second);
    }
}
