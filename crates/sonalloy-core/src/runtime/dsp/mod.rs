//! Shared realtime-safe DSP primitives.

mod adaa;
mod curves;
mod dc_blocker;
mod dynamics;
mod integer_delay;
mod level;
mod oversampler;
mod svf;

pub(crate) use adaa::{
    Adaa1State, Adaa2State, HardClipShaper, SinWavefolder, TanhShaper, TubeShaper,
};
pub(crate) use curves::{
    OCTAVE_CROSSFADE_WIDTH, cosine_fade_gain, octave_crossfade, one_pole, smoothstep,
};
pub(crate) use dc_blocker::{DcBlocker, StereoDcBlocker};
pub(crate) use dynamics::{ProgramDependentRelease, RmsDetector, attack_release};
pub(crate) use integer_delay::{MonoIntegerDelay, StereoIntegerDelay};
pub(crate) use level::{db_to_linear, level_to_db};
pub(crate) use oversampler::{
    MonoOversampler, OversamplingFactor, TRUE_PEAK_GROUP_DELAY_FRAMES, TruePeakChannel,
};
pub(crate) use svf::{SvfCoefficients, SvfFilter, SvfMode};
