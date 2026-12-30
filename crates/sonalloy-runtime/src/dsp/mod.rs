//! Shared realtime-safe DSP primitives.

mod adaa;
mod biquad;
mod dc_blocker;
mod dynamics;
mod integer_delay;
mod oversampler;
mod scalar;
mod svf;

pub(crate) use adaa::{
    Adaa1State, Adaa2State, HardClipShaper, SinWavefolder, TanhShaper, TubeShaper,
};
pub use biquad::one_pole_coeff;
pub(crate) use biquad::{BiquadCoefficients, BiquadState, OnePoleState, flush_denormal};
pub(crate) use dc_blocker::{DEFAULT_DC_BLOCKER_CUTOFF_HZ, DcBlocker, StereoDcBlocker};
pub(crate) use dynamics::{ProgramDependentRelease, RmsDetector, attack_release};
pub(crate) use integer_delay::{MonoIntegerDelay, StereoIntegerDelay};
pub use oversampler::TRUE_PEAK_GROUP_DELAY_FRAMES;
pub(crate) use oversampler::{MonoOversampler, OversamplingFactor, TruePeakChannel};
pub(crate) use scalar::{
    bipolar_f32, cosine_fade_gain, cubic_interpolate, db_to_linear_f64, octave_band_blend,
    one_pole, smoothstep, splitmix64_finalizer, unit_f32,
};
pub use scalar::{db_to_linear, level_to_db};
pub(crate) use svf::SvfFilter;
pub use svf::{SvfCoefficients, SvfMode};
