//! Control evaluation shared by the LFO-modulated stereo effects.

use super::ValueSpan;

/// Rate, depth, feedback, width, and mix spans of one modulated effect render span.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModulationFxSpans {
    pub(crate) rate_hz: ValueSpan,
    pub(crate) depth: ValueSpan,
    pub(crate) feedback: ValueSpan,
    pub(crate) width: ValueSpan,
    pub(crate) mix: ValueSpan,
}

/// Control values of one frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct ModulationFxControls {
    pub(super) rate_hz: f32,
    pub(super) depth: f32,
    pub(super) feedback: f32,
    pub(super) width: f32,
    pub(super) mix: f32,
}

impl ModulationFxSpans {
    /// Evaluate every control at `index` of a span of `frames`.
    pub(super) fn at(&self, index: usize, frames: usize) -> ModulationFxControls {
        ModulationFxControls {
            rate_hz: self.rate_hz.value_at(index, frames),
            depth: self.depth.value_at(index, frames),
            feedback: self.feedback.value_at(index, frames),
            width: self.width.value_at(index, frames),
            mix: self.mix.value_at(index, frames),
        }
    }
}

/// Sine LFO whose right channel leads by half a cycle scaled by the stereo width.
#[derive(Debug, Clone, Copy)]
pub(super) struct StereoLfo {
    phase: f32,
    sample_rate: f32,
}

impl StereoLfo {
    pub(super) fn new(sample_rate: f32) -> Self {
        Self {
            phase: 0.0,
            sample_rate,
        }
    }

    /// Left and right LFO values with the cycle shifted by `offset`.
    pub(super) fn values(self, offset: f32, width: f32) -> (f32, f32) {
        let left_phase = self.phase + offset;
        (
            (std::f32::consts::TAU * left_phase).sin(),
            (std::f32::consts::TAU * (left_phase + 0.5 * width)).sin(),
        )
    }

    /// Advance the phase by one frame at `rate_hz`.
    pub(super) fn advance(&mut self, rate_hz: f32) {
        self.phase = (self.phase + rate_hz / self.sample_rate).fract();
    }

    pub(super) fn reset(&mut self) {
        self.phase = 0.0;
    }
}

/// Crossfade from the dry to the wet signal by `mix`.
pub(super) fn dry_wet(dry: f32, wet: f32, mix: f32) -> f32 {
    dry * (1.0 - mix) + wet * mix
}
