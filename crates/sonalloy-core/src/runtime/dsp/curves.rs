//! Numeric shaping helpers.

/// One-pole smoothing step from `current` toward `input`.
pub(crate) fn one_pole(current: f32, input: f32, coeff: f32) -> f32 {
    input + coeff * (current - input)
}

/// Smooth Hermite interpolation that maps `0..=1` onto an S-curve.
pub(crate) fn smoothstep(value: f32) -> f32 {
    value * value * (3.0 - 2.0 * value)
}

/// Octave width of the crossfade between adjacent harmonic bands.
pub(crate) const OCTAVE_CROSSFADE_WIDTH: f64 = 1.5 / 12.0;

/// Fade-in weight for a boundary `distance` octaves below the next band.
pub(crate) fn octave_crossfade(distance: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let progress = (distance / OCTAVE_CROSSFADE_WIDTH) as f32;
    smoothstep(progress)
}

/// Raised-cosine fade gain from `remaining` frames over `fade_frames`.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn cosine_fade_gain(remaining: f64, fade_frames: usize) -> f32 {
    if fade_frames == 0 {
        return 1.0;
    }
    if remaining <= 0.0 {
        return 0.0;
    }
    let fade = fade_frames as f64;
    if remaining >= fade {
        return 1.0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let gain = f64::midpoint(1.0, -(std::f64::consts::PI * remaining / fade).cos()) as f32;
    gain
}
