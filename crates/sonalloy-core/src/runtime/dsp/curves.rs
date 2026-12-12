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
const OCTAVE_CROSSFADE_WIDTH: f64 = 1.5 / 12.0;

/// Blend between band `safe - 1` and the band-limited `safe` band, where `distance` is the
/// octave margin past the boundary of `safe - 1`.
///
/// Returns the lower band, the upper band, and the weight of the upper band. `safe` must be at
/// least one.
pub(crate) fn octave_band_blend(safe: usize, distance: f64) -> (usize, usize, f32) {
    if distance >= OCTAVE_CROSSFADE_WIDTH {
        return (safe, safe, 0.0);
    }
    #[allow(clippy::cast_possible_truncation)]
    let progress = (distance / OCTAVE_CROSSFADE_WIDTH) as f32;
    (safe - 1, safe, smoothstep(progress))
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
    {
        f64::midpoint(1.0, -(std::f64::consts::PI * remaining / fade).cos()) as f32
    }
}
