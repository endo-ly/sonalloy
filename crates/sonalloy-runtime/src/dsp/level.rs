//! Amplitude and decibel conversions.

/// Linear amplitude floor used when a level is converted to decibels.
const LEVEL_FLOOR: f32 = 1.0e-12;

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
