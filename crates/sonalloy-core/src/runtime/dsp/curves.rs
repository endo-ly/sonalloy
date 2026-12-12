//! Numeric shaping helpers.

/// One-pole smoothing step from `current` toward `input`.
pub(crate) fn one_pole(current: f32, input: f32, coeff: f32) -> f32 {
    input + coeff * (current - input)
}

/// Smooth Hermite interpolation that maps `0..=1` onto an S-curve.
pub(crate) fn smoothstep(value: f32) -> f32 {
    value * value * (3.0 - 2.0 * value)
}
