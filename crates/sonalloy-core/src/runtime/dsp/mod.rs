//! Shared realtime-safe DSP primitives.

mod adaa;
mod dc_blocker;
mod dynamics;
mod integer_delay;
mod oversampler;
mod svf;

pub(crate) use adaa::{
    Adaa1State, Adaa2State, HardClipShaper, SinWavefolder, TanhShaper, TubeShaper,
};
pub(crate) use dc_blocker::{DcBlocker, StereoDcBlocker};
pub(crate) use dynamics::{
    ProgramDependentRelease, RmsDetector, level_to_db, one_pole, smoothstep,
};
pub(crate) use integer_delay::StereoIntegerDelay;
pub(crate) use oversampler::{
    MonoOversampler, OversamplingFactor, TRUE_PEAK_GROUP_DELAY_FRAMES, TruePeakChannel,
};
pub(crate) use svf::{SvfCoefficients, SvfFilter, SvfMode};
