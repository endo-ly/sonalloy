//! Dynamics state models and level helpers.

/// Linear amplitude floor used when a detector level is converted to decibels.
const LEVEL_FLOOR: f32 = 1.0e-12;

/// Program level in decibels that saturates the slow release.
const PROGRAM_RELEASE_DIVISOR_DB: f32 = 6.0;

/// Convert a non-negative detector amplitude to decibels without leaving the finite range.
pub(crate) fn level_to_db(level: f32) -> f32 {
    20.0 * level.max(LEVEL_FLOOR).log10()
}

/// One-pole smoothing step from `current` toward `input`.
pub(crate) fn one_pole(current: f32, input: f32, coeff: f32) -> f32 {
    input + coeff * (current - input)
}

/// Smooth Hermite interpolation that maps `0..=1` onto an S-curve.
pub(crate) fn smoothstep(value: f32) -> f32 {
    value * value * (3.0 - 2.0 * value)
}

/// Program-dependent dual release shared by the limiter and the compressor.
///
/// The program level follows the applied reduction with a slow average, and the release
/// coefficient moves from the fast to the slow time constant as the average deepens.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProgramDependentRelease {
    program_coeff: f32,
    release_fast_coeff: f32,
    release_slow_coeff: f32,
    program_db: f32,
}

impl ProgramDependentRelease {
    /// Create the model from the compiled coefficients.
    pub(crate) fn new(
        program_coeff: f32,
        release_fast_coeff: f32,
        release_slow_coeff: f32,
    ) -> Self {
        Self {
            program_coeff,
            release_fast_coeff,
            release_slow_coeff,
            program_db: 0.0,
        }
    }

    /// Track the sustained program level from the current reduction.
    pub(crate) fn advance(&mut self, reduction_db: f32) {
        self.program_db = one_pole(self.program_db, reduction_db, self.program_coeff);
    }

    /// Return the release coefficient for the tracked program level.
    pub(crate) fn release_coeff(&self) -> f32 {
        let beta = (-self.program_db / PROGRAM_RELEASE_DIVISOR_DB).clamp(0.0, 1.0);
        self.release_fast_coeff + beta * (self.release_slow_coeff - self.release_fast_coeff)
    }

    /// Clear the tracked program level.
    pub(crate) fn reset(&mut self) {
        self.program_db = 0.0;
    }
}

/// Exponentially smoothed RMS detector for one channel.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RmsDetector {
    coeff: f32,
    power: f32,
}

impl RmsDetector {
    /// Create a detector with the requested averaging coefficient.
    pub(crate) fn new(coeff: f32) -> Self {
        Self { coeff, power: 0.0 }
    }

    /// Return the smoothed RMS level of the current power sample.
    pub(crate) fn process(&mut self, power: f32) -> f32 {
        self.power = one_pole(self.power, power, self.coeff);
        self.power.sqrt()
    }

    /// Clear the averaged power.
    pub(crate) fn reset(&mut self) {
        self.power = 0.0;
    }
}
