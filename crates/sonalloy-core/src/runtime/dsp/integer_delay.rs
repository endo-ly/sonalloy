//! Fixed-length integer delay lines.

/// Mono delay with a per-call length for feedforward comb taps.
#[derive(Debug, Clone)]
pub(crate) struct MonoIntegerDelay {
    samples: Vec<f32>,
    position: usize,
}

impl MonoIntegerDelay {
    /// Allocate a delay whose length can be set per call up to `capacity` frames.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            samples: vec![0.0; capacity.max(1)],
            position: 0,
        }
    }

    /// Return the value written `delay` frames ago and store `input`.
    ///
    /// A zero-length tap reports silence because the comb has no delayed copy.
    pub(crate) fn process(&mut self, input: f32, delay: usize) -> f32 {
        if delay == 0 {
            return 0.0;
        }
        let length = self.samples.len();
        let read = (self.position + length - delay) % length;
        let delayed = self.samples[read];
        self.samples[self.position] = input;
        self.position = (self.position + 1) % length;
        delayed
    }

    /// Clear the buffer and rewind the write position.
    pub(crate) fn reset(&mut self) {
        self.samples.fill(0.0);
        self.position = 0;
    }
}

/// Stereo delay whose read and write share one position.
///
/// A zero-frame delay passes the input through, so callers can keep one code path for the
/// passthrough and delayed cases.
#[derive(Debug, Clone)]
pub(crate) struct StereoIntegerDelay {
    left: Vec<f32>,
    right: Vec<f32>,
    position: usize,
}

impl StereoIntegerDelay {
    /// Allocate a delay of `frames`.
    pub(crate) fn new(frames: usize) -> Self {
        Self {
            left: vec![0.0; frames],
            right: vec![0.0; frames],
            position: 0,
        }
    }

    /// Return the sample written `frames` ago and store the current input.
    pub(crate) fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.left.is_empty() {
            return (left, right);
        }
        let delayed = (self.left[self.position], self.right[self.position]);
        self.left[self.position] = left;
        self.right[self.position] = right;
        self.position = (self.position + 1) % self.left.len();
        delayed
    }

    /// Clear the buffer and rewind the write position.
    pub(crate) fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.position = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::{MonoIntegerDelay, StereoIntegerDelay};

    #[test]
    fn a_delay_of_n_frames_returns_the_input_from_n_frames_ago() {
        let mut delay = StereoIntegerDelay::new(2);

        let outputs = [
            delay.process(1.0, -1.0),
            delay.process(2.0, -2.0),
            delay.process(3.0, -3.0),
            delay.process(4.0, -4.0),
        ];

        assert_eq!(outputs, [(0.0, 0.0), (0.0, 0.0), (1.0, -1.0), (2.0, -2.0)]);
    }

    #[test]
    fn a_zero_length_delay_passes_the_input_through() {
        let mut delay = StereoIntegerDelay::new(0);

        assert_eq!(delay.process(0.25, -0.5), (0.25, -0.5));
        assert_eq!(delay.process(-0.75, 1.0), (-0.75, 1.0));
    }

    #[test]
    fn a_mono_tap_returns_the_input_from_the_requested_delay() {
        let mut delay = MonoIntegerDelay::new(4);

        assert_eq!(delay.process(1.0, 2), 0.0);
        assert_eq!(delay.process(2.0, 2), 0.0);
        assert_eq!(delay.process(3.0, 2), 1.0);
        assert_eq!(delay.process(4.0, 2), 2.0);
    }

    #[test]
    fn reset_restores_the_initial_output() {
        let mut delay = StereoIntegerDelay::new(3);
        let _ = delay.process(1.0, 1.0);
        let _ = delay.process(2.0, 2.0);

        delay.reset();

        assert_eq!(delay.process(5.0, 5.0), (0.0, 0.0));
    }
}
