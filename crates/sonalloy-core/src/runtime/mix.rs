use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4};

use super::modulation::ValueSpan;

/// Constant-power matrix applied to an already-stereo generator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StereoPanMatrix {
    /// Left input to left output.
    pub(crate) ll: f32,
    /// Right input to left output.
    pub(crate) rl: f32,
    /// Left input to right output.
    pub(crate) lr: f32,
    /// Right input to right output.
    pub(crate) rr: f32,
}

impl StereoPanMatrix {
    pub(crate) fn apply(self, left: f32, right: f32) -> (f32, f32) {
        (
            self.ll.mul_add(left, self.rl * right),
            self.lr.mul_add(left, self.rr * right),
        )
    }
}

/// Convert a normalized pan value to constant-power stereo gains.
#[must_use]
pub(crate) fn constant_power_pan(pan: f32) -> (f32, f32) {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * FRAC_PI_4;
    (angle.cos(), angle.sin())
}

/// Constant-power pan that folds both input channels into the destination.
#[must_use]
pub(crate) fn stereo_combined_pan(pan: f32) -> StereoPanMatrix {
    let pan = pan.clamp(-1.0, 1.0);
    if pan <= 0.0 {
        let (sin_phi, cos_phi) = ((-pan) * FRAC_PI_2).sin_cos();
        StereoPanMatrix {
            ll: FRAC_1_SQRT_2,
            rl: FRAC_1_SQRT_2 * sin_phi,
            lr: 0.0,
            rr: FRAC_1_SQRT_2 * cos_phi,
        }
    } else {
        let (sin_phi, cos_phi) = (pan * FRAC_PI_2).sin_cos();
        StereoPanMatrix {
            ll: FRAC_1_SQRT_2 * cos_phi,
            rl: 0.0,
            lr: FRAC_1_SQRT_2 * sin_phi,
            rr: FRAC_1_SQRT_2,
        }
    }
}

/// Sample-by-sample constant-power gains for a mono component.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MonoPanStepper {
    left: f32,
    right: f32,
    cos_step: f32,
    sin_step: f32,
    frames: usize,
    index: usize,
}

impl MonoPanStepper {
    pub(crate) fn new(pan: ValueSpan, frames: usize) -> Self {
        let (left, right) = constant_power_pan(pan.start);
        let delta = if frames == 0 {
            0.0
        } else {
            #[allow(clippy::cast_precision_loss)]
            let frames = frames as f32;
            let (end_left, end_right) = constant_power_pan(pan.end);
            let start_angle = right.atan2(left);
            let end_angle = end_right.atan2(end_left);
            (end_angle - start_angle) / frames
        };
        let (sin_step, cos_step) = delta.sin_cos();
        Self {
            left,
            right,
            cos_step,
            sin_step,
            frames,
            index: 0,
        }
    }

    pub(crate) fn next_gains(&mut self) -> (f32, f32) {
        let gains = (self.left, self.right);
        if self.index < self.frames {
            let next_left = self
                .left
                .mul_add(self.cos_step, -(self.right * self.sin_step));
            let next_right = self.right.mul_add(self.cos_step, self.left * self.sin_step);
            self.left = next_left;
            self.right = next_right;
            self.index += 1;
        }
        gains
    }
}

/// Constant-power matrix for each sample of a stereo component span.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StereoPanStepper {
    static_matrix: Option<StereoPanMatrix>,
    pan_start: f32,
    pan_step: f32,
    frames: usize,
    index: usize,
}

impl StereoPanStepper {
    pub(crate) fn new(pan: ValueSpan, frames: usize) -> Self {
        let static_matrix =
            ((pan.end - pan.start).abs() <= f32::EPSILON).then(|| stereo_combined_pan(pan.start));
        let pan_step = if frames == 0 {
            0.0
        } else {
            #[allow(clippy::cast_precision_loss)]
            let frames = frames as f32;
            (pan.end - pan.start) / frames
        };
        Self {
            static_matrix,
            pan_start: pan.start,
            pan_step,
            frames,
            index: 0,
        }
    }

    pub(crate) fn next_matrix(&mut self) -> StereoPanMatrix {
        if let Some(matrix) = self.static_matrix {
            return matrix;
        }
        #[allow(clippy::cast_precision_loss)]
        let pan = self.pan_start + self.pan_step * self.index as f32;
        self.index = (self.index + 1).min(self.frames);
        stereo_combined_pan(pan)
    }
}

pub(crate) fn mix_component(
    frames: usize,
    component: &[f32],
    left: &mut [f32],
    right: &mut [f32],
    pan_distribution: f32,
    spread: ValueSpan,
    normalization: f32,
) -> bool {
    if !normalization.is_finite()
        || normalization <= 0.0
        || component.len() < frames
        || left.len() < frames
        || right.len() < frames
    {
        return false;
    }
    let mut pan = MonoPanStepper::new(
        ValueSpan::linear(
            pan_distribution * spread.start,
            pan_distribution * spread.end,
        ),
        frames,
    );
    for (index, sample) in component.iter().take(frames).copied().enumerate() {
        if !sample.is_finite() {
            return false;
        }
        let (left_gain, right_gain) = pan.next_gains();
        left[index] += sample * left_gain * normalization;
        right[index] += sample * right_gain * normalization;
        if !left[index].is_finite() || !right[index].is_finite() {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mix_component_sample(
    index: usize,
    frames: usize,
    sample: f32,
    left: &mut [f32],
    right: &mut [f32],
    left_gain: ValueSpan,
    right_gain: ValueSpan,
    normalization: f32,
) -> bool {
    if !sample.is_finite()
        || !normalization.is_finite()
        || normalization <= 0.0
        || left.len() <= index
        || right.len() <= index
    {
        return false;
    }
    left[index] += sample * left_gain.value_at(index, frames) * normalization;
    right[index] += sample * right_gain.value_at(index, frames) * normalization;
    left[index].is_finite() && right[index].is_finite()
}

#[cfg(test)]
mod tests {
    use super::{
        MonoPanStepper, StereoPanStepper, constant_power_pan, mix_component, stereo_combined_pan,
    };
    use crate::runtime::modulation::ValueSpan;

    fn rms(samples: &[f32]) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    #[test]
    fn constant_power_pan_has_equal_center_power() {
        let (left, right) = constant_power_pan(0.0);
        assert!((left - right).abs() < 1.0e-6);
        assert!((left.mul_add(left, right * right) - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn mono_and_stereo_center_pan_levels_match_within_0_01_db() {
        let frames = 64;
        let amplitude = 0.5;
        let mono = vec![amplitude; frames];
        let mut mono_left = vec![0.0; frames];
        let mut mono_right = vec![0.0; frames];
        assert!(mix_component(
            frames,
            &mono,
            &mut mono_left,
            &mut mono_right,
            0.0,
            ValueSpan::linear(0.0, 0.0),
            1.0,
        ));

        let mut stereo_left = vec![0.0; frames];
        let mut stereo_right = vec![0.0; frames];
        let mut stepper = StereoPanStepper::new(ValueSpan::linear(0.0, 0.0), frames);
        for frame in 0..frames {
            let matrix = stepper.next_matrix();
            let (left, right) = matrix.apply(amplitude, amplitude);
            stereo_left[frame] += left;
            stereo_right[frame] += right;
        }

        let mono_db = 20.0 * (rms(&mono_left) / rms(&stereo_left)).log10();
        assert!(mono_db.abs() < 0.01);
        assert!((rms(&mono_right) - rms(&stereo_right)).abs() < 1.0e-6);
    }

    #[test]
    fn stereo_combined_pan_preserves_constant_power_and_both_channels() {
        for pan in [-1.0_f32, -0.5, 0.0, 0.5, 1.0] {
            let matrix = stereo_combined_pan(pan);
            // Uncorrelated unit-power inputs sum to the squared matrix norm.
            let power = matrix.ll * matrix.ll
                + matrix.rl * matrix.rl
                + matrix.lr * matrix.lr
                + matrix.rr * matrix.rr;
            assert!((power - 1.0).abs() < 1.0e-4, "pan {pan} power {power}");
        }

        let hard_left = stereo_combined_pan(-1.0);
        let (left, right) = hard_left.apply(0.0, 1.0);
        assert!((left - std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-6);
        assert!(right.abs() < 1.0e-6);
    }

    #[test]
    fn fast_pan_sweep_maintains_constant_power_without_center_dip() {
        let frames = 32;
        let mut stepper = MonoPanStepper::new(ValueSpan::linear(-1.0, 1.0), frames);
        for _ in 0..frames {
            let (left, right) = stepper.next_gains();
            let power = left.mul_add(left, right * right);
            assert!((power - 1.0).abs() < 1.0e-4);
        }
    }

    #[test]
    fn dynamic_stereo_pan_sweep_reaches_both_edges() {
        let frames = 32;
        let mut stepper = StereoPanStepper::new(ValueSpan::linear(-1.0, 1.0), frames);
        let mut powers = Vec::with_capacity(frames);
        for _ in 0..frames {
            let matrix = stepper.next_matrix();
            powers.push(
                matrix.ll * matrix.ll
                    + matrix.rl * matrix.rl
                    + matrix.lr * matrix.lr
                    + matrix.rr * matrix.rr,
            );
        }
        assert!(powers.iter().all(|power| (power - 1.0).abs() < 1.0e-4));
    }
}
