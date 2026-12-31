//! Scalar conversions, shaping, interpolation, and deterministic random helpers.

/// Linear amplitude floor used when a level is converted to decibels.
const LEVEL_FLOOR: f32 = 1.0e-12;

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

/// Cubic Hermite interpolation between `p1` and `p2`.
pub(crate) fn cubic_interpolate(p0: f32, p1: f32, p2: f32, p3: f32, fraction: f32) -> f32 {
    let a = 0.5 * (p2 - p0);
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = 0.5 * (p3 - p0) + 1.5 * (p1 - p2);
    ((c.mul_add(fraction, b)).mul_add(fraction, a)).mul_add(fraction, p1)
}

/// Convert a gain in decibels to linear amplitude.
#[must_use]
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Convert a gain in decibels to linear amplitude in double precision.
pub(crate) fn db_to_linear_f64(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

/// Convert a non-negative amplitude to decibels without leaving the finite range.
#[must_use]
pub fn level_to_db(level: f32) -> f32 {
    20.0 * level.max(LEVEL_FLOOR).log10()
}

/// Finalize a `SplitMix64` counter into a well-mixed random word.
pub(crate) fn splitmix64_finalizer(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Convert random bits into a uniform value in `[0, 1)`.
pub(crate) fn unit_f32(value: u64) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    {
        (value >> 40) as f32 / (1_u32 << 24) as f32
    }
}

/// Convert random bits into a uniform value in `[-1, 1)`.
pub(crate) fn bipolar_f32(value: u64) -> f32 {
    unit_f32(value) * 2.0 - 1.0
}
