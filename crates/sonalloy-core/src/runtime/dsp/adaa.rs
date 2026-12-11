//! First- and second-order antiderivative anti-aliasing.

const ADAA1_EPSILON: f64 = 1.0e-5;
const ADAA2_EPSILON: f64 = 1.0e-4;

/// A nonlinear function together with its first antiderivative.
pub(crate) trait Adaa1Kernel {
    /// Evaluate `f(x)`.
    fn eval(&self, x: f64) -> f64;

    /// Evaluate `F1(x) = ∫ f(x) dx`.
    fn antiderivative1(&self, x: f64) -> f64;
}

/// A nonlinear function together with its second antiderivative.
pub(crate) trait Adaa2Kernel: Adaa1Kernel {
    /// Evaluate `F2(x) = ∫ F1(x) dx`.
    fn antiderivative2(&self, x: f64) -> f64;
}

/// `tanh(x)` used for symmetric soft saturation.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TanhShaper;

impl Adaa1Kernel for TanhShaper {
    #[inline]
    fn eval(&self, x: f64) -> f64 {
        x.tanh()
    }

    #[inline]
    fn antiderivative1(&self, x: f64) -> f64 {
        // ln(cosh(x)) in a form that does not overflow for large magnitudes.
        x.abs() + (1.0 + (-2.0 * x.abs()).exp()).ln() - std::f64::consts::LN_2
    }
}

/// Asymmetric tube saturation with even harmonics.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TubeShaper;

impl Adaa1Kernel for TubeShaper {
    #[inline]
    fn eval(&self, x: f64) -> f64 {
        if x >= 0.0 {
            x.tanh()
        } else {
            x / (1.0 - 0.5 * x)
        }
    }

    #[inline]
    fn antiderivative1(&self, x: f64) -> f64 {
        if x >= 0.0 {
            TanhShaper.antiderivative1(x)
        } else {
            -2.0 * x - 4.0 * (1.0 - 0.5 * x).ln()
        }
    }
}

/// Symmetric hard clip used for aggressive distortion.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HardClipShaper;

impl Adaa1Kernel for HardClipShaper {
    #[inline]
    fn eval(&self, x: f64) -> f64 {
        x.clamp(-1.0, 1.0)
    }

    #[inline]
    fn antiderivative1(&self, x: f64) -> f64 {
        if x.abs() <= 1.0 {
            0.5 * x * x
        } else {
            x.abs() - 0.5
        }
    }
}

impl Adaa2Kernel for HardClipShaper {
    #[inline]
    fn antiderivative2(&self, x: f64) -> f64 {
        if x > 1.0 {
            0.5 * x * x - 0.5 * x + 1.0 / 6.0
        } else if x < -1.0 {
            -0.5 * x * x - 0.5 * x - 1.0 / 6.0
        } else {
            x * x * x / 6.0
        }
    }
}

/// `sin(x)` fold used as a wavefolder.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SinWavefolder;

impl Adaa1Kernel for SinWavefolder {
    #[inline]
    fn eval(&self, x: f64) -> f64 {
        x.sin()
    }

    #[inline]
    fn antiderivative1(&self, x: f64) -> f64 {
        -x.cos()
    }
}

impl Adaa2Kernel for SinWavefolder {
    #[inline]
    fn antiderivative2(&self, x: f64) -> f64 {
        -x.sin()
    }
}

/// First-order ADAA state for one signal path.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Adaa1State {
    x1: f64,
    f1_x1: f64,
    initialized: bool,
}

impl Adaa1State {
    /// Clear the stored sample history.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Process one sample through the antiderivative difference.
    pub(crate) fn process<K: Adaa1Kernel>(&mut self, kernel: &K, input: f32) -> f32 {
        let x = f64::from(input);
        let f1_x = kernel.antiderivative1(x);
        let output = if self.initialized {
            let delta = x - self.x1;
            if delta.abs() >= ADAA1_EPSILON {
                (f1_x - self.f1_x1) / delta
            } else {
                kernel.eval(x.midpoint(self.x1))
            }
        } else {
            kernel.eval(x)
        };
        self.x1 = x;
        self.f1_x1 = f1_x;
        self.initialized = true;
        #[allow(clippy::cast_possible_truncation)]
        {
            output as f32
        }
    }
}

/// Second-order ADAA state for one signal path.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Adaa2State {
    x1: f64,
    x2: f64,
    f2_x1: f64,
    d1_previous: f64,
    initialized_count: u8,
}

impl Adaa2State {
    /// Clear the stored sample history.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Process one sample through the second antiderivative difference.
    pub(crate) fn process<K: Adaa2Kernel>(&mut self, kernel: &K, input: f32) -> f32 {
        let x = f64::from(input);
        let f2_x = kernel.antiderivative2(x);
        let output = if self.initialized_count == 0 {
            kernel.eval(x)
        } else {
            let d1_current = first_divided_difference(kernel, x, self.x1, f2_x, self.f2_x1);
            let output = if self.initialized_count == 1 {
                fallback2(kernel, x, self.x1, x)
            } else {
                let delta = x - self.x2;
                if delta.abs() >= ADAA2_EPSILON {
                    2.0 * (d1_current - self.d1_previous) / delta
                } else {
                    fallback2(kernel, x, self.x1, self.x2)
                }
            };
            self.d1_previous = d1_current;
            output
        };
        self.x2 = self.x1;
        self.x1 = x;
        self.f2_x1 = f2_x;
        self.initialized_count = self.initialized_count.saturating_add(1);
        #[allow(clippy::cast_possible_truncation)]
        {
            output as f32
        }
    }
}

fn first_divided_difference<K: Adaa2Kernel>(
    kernel: &K,
    x_a: f64,
    x_b: f64,
    f2_a: f64,
    f2_b: f64,
) -> f64 {
    let delta = x_a - x_b;
    if delta.abs() >= ADAA2_EPSILON {
        (f2_a - f2_b) / delta
    } else {
        kernel.antiderivative1(x_a.midpoint(x_b))
    }
}

fn fallback2<K: Adaa2Kernel>(kernel: &K, x: f64, x1: f64, x2: f64) -> f64 {
    let midpoint = x.midpoint(x2);
    let delta = midpoint - x1;
    if delta.abs() >= ADAA2_EPSILON {
        let f1_midpoint = kernel.antiderivative1(midpoint);
        let d1 = first_divided_difference(
            kernel,
            midpoint,
            x1,
            kernel.antiderivative2(midpoint),
            kernel.antiderivative2(x1),
        );
        2.0 * (f1_midpoint - d1) / delta
    } else {
        kernel.eval(midpoint.midpoint(x1))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Adaa1Kernel, Adaa1State, Adaa2State, HardClipShaper, SinWavefolder, TanhShaper, TubeShaper,
    };

    fn slow_sine(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * 0.1 * index as f64 / 48_000.0;
                #[allow(clippy::cast_possible_truncation)]
                {
                    phase.sin() as f32
                }
            })
            .collect()
    }

    #[allow(clippy::cast_possible_truncation)]
    fn reference<K: Adaa1Kernel>(kernel: &K, input: f32) -> f32 {
        kernel.eval(f64::from(input)) as f32
    }

    #[test]
    fn first_order_variants_track_the_kernel_for_slow_inputs() {
        let mut tanh = Adaa1State::default();
        let mut tube = Adaa1State::default();
        let mut sine = Adaa1State::default();
        for input in slow_sine(256) {
            let tanh_output = tanh.process(&TanhShaper, input);
            let tube_output = tube.process(&TubeShaper, input);
            let sine_output = sine.process(&SinWavefolder, input);
            assert!((tanh_output - reference(&TanhShaper, input)).abs() < 2.0e-5);
            assert!((tube_output - reference(&TubeShaper, input)).abs() < 2.0e-5);
            assert!((sine_output - reference(&SinWavefolder, input)).abs() < 2.0e-5);
        }
    }

    #[test]
    fn second_order_variants_track_the_kernel_for_slow_inputs() {
        let mut hard_clip = Adaa2State::default();
        let mut sine = Adaa2State::default();
        for input in slow_sine(256) {
            let hard_clip_output = hard_clip.process(&HardClipShaper, input);
            let sine_output = sine.process(&SinWavefolder, input);
            assert!((hard_clip_output - reference(&HardClipShaper, input)).abs() < 2.0e-5);
            assert!((sine_output - reference(&SinWavefolder, input)).abs() < 2.0e-5);
        }
    }

    #[test]
    fn nearly_equal_samples_fall_back_to_midpoint_evaluation() {
        let mut first = Adaa1State::default();
        let mut second = Adaa2State::default();
        for input in [-0.75_f32, -0.75 + 1.0e-8, -0.75 - 1.0e-8] {
            let output = first.process(&TubeShaper, input);
            assert!(output.is_finite());
            assert!((output - reference(&TubeShaper, input)).abs() < 2.0e-5);
        }
        for input in [0.25_f32, 0.25 + 1.0e-8, 0.25 - 1.0e-8] {
            let output = second.process(&HardClipShaper, input);
            assert!(output.is_finite());
            assert!((output - reference(&HardClipShaper, input)).abs() < 2.0e-5);
        }
    }

    #[test]
    fn reset_reproduces_the_initial_sequence() {
        let input = slow_sine(256);
        let mut state = Adaa2State::default();
        let first: Vec<f32> = input
            .iter()
            .map(|sample| state.process(&SinWavefolder, *sample))
            .collect();
        state.reset();
        let second: Vec<f32> = input
            .iter()
            .map(|sample| state.process(&SinWavefolder, *sample))
            .collect();
        assert_eq!(first, second);
    }
}
