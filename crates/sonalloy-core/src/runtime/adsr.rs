use std::f32::consts::PI;

use crate::compiler::CompiledAdsr;
use crate::definition::AdsrCurve;

/// Runtime state of one ADSR envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdsrState {
    /// No note is sounding.
    Idle,
    /// Rising toward full level.
    Attack,
    /// Falling toward sustain level.
    Decay,
    /// Holding the configured sustain level.
    Sustain,
    /// Falling to silence after Note Off.
    Release,
}

/// Sample-accurate ADSR state machine.
#[derive(Debug, Clone)]
pub(crate) struct AdsrRuntime {
    config: CompiledAdsr,
    state: AdsrState,
    level: f32,
    start_level: f32,
    elapsed: usize,
}

impl AdsrRuntime {
    pub(crate) fn new(config: CompiledAdsr) -> Self {
        Self {
            config,
            state: AdsrState::Idle,
            level: 0.0,
            start_level: 0.0,
            elapsed: 0,
        }
    }

    pub(crate) fn note_on(&mut self) {
        self.state = AdsrState::Attack;
        self.level = 0.0;
        self.start_level = 0.0;
        self.elapsed = 0;
        self.skip_zero_duration_segments();
    }

    /// Restart the attack from the current level without resetting dependent DSP state.
    pub(crate) fn retrigger(&mut self) {
        self.start_level = self.level;
        self.elapsed = 0;
        self.state = AdsrState::Attack;
        self.skip_zero_duration_segments();
    }

    pub(crate) fn note_off(&mut self) {
        if matches!(self.state, AdsrState::Idle | AdsrState::Release) {
            return;
        }
        let current_level = self.level.clamp(0.0, 1.0);
        self.state = AdsrState::Release;
        self.start_level = current_level;
        self.elapsed = 0;
        if self.config.release_samples == 0 {
            self.reset();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.state = AdsrState::Idle;
        self.level = 0.0;
        self.start_level = 0.0;
        self.elapsed = 0;
    }

    pub(crate) fn next_sample(&mut self) -> f32 {
        loop {
            match self.state {
                AdsrState::Idle => return 0.0,
                AdsrState::Attack => {
                    if self.config.attack_samples == 0 {
                        self.state = AdsrState::Decay;
                        self.level = 1.0;
                        self.elapsed = 0;
                        continue;
                    }
                    let level = self.current_value();
                    self.level = level;
                    self.elapsed = self.elapsed.saturating_add(1);
                    if self.elapsed >= self.config.attack_samples {
                        self.state = AdsrState::Decay;
                        self.level = 1.0;
                        self.elapsed = 0;
                        self.skip_zero_duration_segments();
                    }
                    return level;
                }
                AdsrState::Decay => {
                    if self.config.decay_samples == 0 {
                        self.state = AdsrState::Sustain;
                        self.level = self.config.sustain_level;
                        self.elapsed = 0;
                        continue;
                    }
                    let level = self.current_value();
                    self.level = level;
                    self.elapsed = self.elapsed.saturating_add(1);
                    if self.elapsed >= self.config.decay_samples {
                        self.state = AdsrState::Sustain;
                        self.level = self.config.sustain_level;
                        self.elapsed = 0;
                    }
                    return level;
                }
                AdsrState::Sustain => return self.config.sustain_level,
                AdsrState::Release => {
                    if self.config.release_samples == 0 {
                        self.reset();
                        continue;
                    }
                    let level = self.current_value();
                    self.level = level;
                    self.elapsed = self.elapsed.saturating_add(1);
                    if self.elapsed >= self.config.release_samples {
                        self.reset();
                    }
                    return level;
                }
            }
        }
    }

    pub(crate) fn span(&mut self, frames: usize) -> (f32, f32) {
        let start = self.current_value();
        self.advance(frames);
        (start, self.current_value())
    }

    pub(crate) fn current_segment_samples(&self) -> Option<usize> {
        match self.state {
            AdsrState::Attack => Some(self.config.attack_samples),
            AdsrState::Decay => Some(self.config.decay_samples),
            AdsrState::Release => Some(self.config.release_samples),
            AdsrState::Idle | AdsrState::Sustain => None,
        }
    }

    pub(crate) fn frames_until_segment_end(&self) -> Option<usize> {
        match self.state {
            AdsrState::Attack => Some(self.config.attack_samples.saturating_sub(self.elapsed)),
            AdsrState::Decay => Some(self.config.decay_samples.saturating_sub(self.elapsed)),
            AdsrState::Release => Some(self.config.release_samples.saturating_sub(self.elapsed)),
            AdsrState::Idle | AdsrState::Sustain => None,
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.state == AdsrState::Idle
    }

    pub(crate) fn current_value(&self) -> f32 {
        match self.state {
            AdsrState::Idle => 0.0,
            AdsrState::Attack => {
                let rise = curve_rise(
                    progress(self.elapsed, self.config.attack_samples),
                    self.config.attack_curve,
                    self.config.curve_k,
                    self.config.curve_norm_inv,
                );
                self.start_level + (1.0 - self.start_level) * rise
            }
            AdsrState::Decay => {
                let fall = curve_fall(
                    progress(self.elapsed, self.config.decay_samples),
                    self.config.decay_curve,
                    self.config.curve_k,
                    self.config.curve_norm_inv,
                );
                self.config.sustain_level + (1.0 - self.config.sustain_level) * fall
            }
            AdsrState::Sustain => self.config.sustain_level,
            AdsrState::Release => {
                let fall = curve_fall(
                    progress(self.elapsed, self.config.release_samples),
                    self.config.release_curve,
                    self.config.curve_k,
                    self.config.curve_norm_inv,
                );
                self.start_level * fall
            }
        }
    }

    fn advance(&mut self, mut frames: usize) {
        self.skip_zero_duration_segments();
        while frames > 0 {
            match self.state {
                AdsrState::Idle | AdsrState::Sustain => {
                    self.level = self.current_value();
                    return;
                }
                AdsrState::Attack => {
                    let remaining = self.config.attack_samples.saturating_sub(self.elapsed);
                    if remaining == 0 {
                        self.state = AdsrState::Decay;
                        self.elapsed = 0;
                        self.level = 1.0;
                        self.skip_zero_duration_segments();
                        continue;
                    }
                    if frames < remaining {
                        self.elapsed += frames;
                        self.level = self.current_value();
                        return;
                    }
                    frames -= remaining;
                    self.state = AdsrState::Decay;
                    self.elapsed = 0;
                    self.level = 1.0;
                    self.skip_zero_duration_segments();
                }
                AdsrState::Decay => {
                    let remaining = self.config.decay_samples.saturating_sub(self.elapsed);
                    if remaining == 0 {
                        self.state = AdsrState::Sustain;
                        self.elapsed = 0;
                        self.level = self.config.sustain_level;
                        continue;
                    }
                    if frames < remaining {
                        self.elapsed += frames;
                        self.level = self.current_value();
                        return;
                    }
                    frames -= remaining;
                    self.state = AdsrState::Sustain;
                    self.elapsed = 0;
                    self.level = self.config.sustain_level;
                }
                AdsrState::Release => {
                    let remaining = self.config.release_samples.saturating_sub(self.elapsed);
                    if remaining == 0 {
                        self.reset();
                        return;
                    }
                    if frames < remaining {
                        self.elapsed += frames;
                        self.level = self.current_value();
                        return;
                    }
                    self.reset();
                    frames -= remaining;
                }
            }
        }
        self.level = self.current_value();
    }
}

fn progress(elapsed: usize, duration: usize) -> f32 {
    if duration == 0 {
        1.0
    } else {
        #[allow(clippy::cast_precision_loss)]
        let progress = elapsed as f32 / duration as f32;
        progress.clamp(0.0, 1.0)
    }
}

fn curve_rise(progress: f32, curve: AdsrCurve, k: f32, norm_inv: f32) -> f32 {
    match curve {
        AdsrCurve::Linear => progress,
        AdsrCurve::Logarithmic => (1.0 - (-k * progress).exp()) * norm_inv,
        AdsrCurve::Exponential => ((-k * (1.0 - progress)).exp() - (-k).exp()) * norm_inv,
        AdsrCurve::SCurve => f32::midpoint(1.0, -(PI * progress).cos()),
    }
}

fn curve_fall(progress: f32, curve: AdsrCurve, k: f32, norm_inv: f32) -> f32 {
    match curve {
        AdsrCurve::Linear => 1.0 - progress,
        AdsrCurve::Logarithmic => 1.0 - (1.0 - (-k * progress).exp()) * norm_inv,
        AdsrCurve::Exponential => ((-k * progress).exp() - (-k).exp()) * norm_inv,
        AdsrCurve::SCurve => f32::midpoint(1.0, (PI * progress).cos()),
    }
}

impl AdsrRuntime {
    fn skip_zero_duration_segments(&mut self) {
        loop {
            match self.state {
                AdsrState::Attack if self.config.attack_samples == 0 => {
                    self.state = AdsrState::Decay;
                    self.level = 1.0;
                }
                AdsrState::Decay if self.config.decay_samples == 0 => {
                    self.state = AdsrState::Sustain;
                    self.level = self.config.sustain_level;
                }
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AdsrRuntime, AdsrState, curve_fall, curve_rise};
    use crate::compiler::{CompileContext, CompiledAdsr, compile_instrument};
    use crate::definition::{AdsrCurve, InstrumentDefinition};
    use crate::process::ProcessSpec;

    fn envelope(
        attack: usize,
        decay: usize,
        sustain: f32,
        release: usize,
        curve: AdsrCurve,
    ) -> AdsrRuntime {
        let k = 60.0_f32 * std::f32::consts::LN_10 / 20.0;
        AdsrRuntime::new(CompiledAdsr {
            attack_samples: attack,
            decay_samples: decay,
            sustain_level: sustain,
            release_samples: release,
            attack_curve: curve,
            decay_curve: curve,
            release_curve: curve,
            curve_k: k,
            curve_norm_inv: 1.0 / (1.0 - (-k).exp()),
        })
    }

    fn compiled_layer_envelope(
        definition: &InstrumentDefinition,
        sample_rate: f64,
    ) -> CompiledAdsr {
        let result = compile_instrument(
            definition,
            &CompileContext {
                definition_base_dir: ".".into(),
                process_spec: ProcessSpec::new(sample_rate, 64, 0, 2).expect("valid spec"),
            },
        );
        result.instrument.expect("definition compiles").layers[0].envelope
    }

    #[test]
    fn zero_duration_segments_advance_without_looping() {
        let mut adsr = envelope(0, 0, 0.5, 0, AdsrCurve::Linear);
        adsr.note_on();
        assert!((adsr.next_sample() - 0.5).abs() < 1.0e-6);
        adsr.note_off();
        assert!(adsr.is_idle());
    }

    #[test]
    fn note_off_during_attack_releases_from_current_level() {
        let mut adsr = envelope(100, 0, 1.0, 10, AdsrCurve::Linear);
        adsr.note_on();
        for _ in 0..50 {
            let _ = adsr.next_sample();
        }
        let before_release = adsr.next_sample();
        adsr.note_off();
        let after_release = adsr.next_sample();
        assert!(after_release <= before_release);
        assert!(after_release > 0.0);
    }

    #[test]
    fn segments_transition_after_the_configured_number_of_samples() {
        let mut adsr = envelope(4, 4, 0.5, 4, AdsrCurve::Exponential);
        adsr.note_on();

        let attack: Vec<_> = (0..4).map(|_| adsr.next_sample()).collect();
        assert_eq!(adsr.state, AdsrState::Decay);
        let decay: Vec<_> = (0..4).map(|_| adsr.next_sample()).collect();
        assert_eq!(adsr.state, AdsrState::Sustain);
        let sustain = adsr.next_sample();

        adsr.note_off();
        for _ in 0..3 {
            let _ = adsr.next_sample();
        }
        assert_eq!(adsr.state, AdsrState::Release);
        let _ = adsr.next_sample();
        assert_eq!(adsr.state, AdsrState::Idle);

        assert!(attack[3] < 1.0);
        assert!((decay[0] - 1.0).abs() < 1.0e-6);
        assert!(decay[3] > 0.5);
        assert!((sustain - 0.5).abs() < 1.0e-6);
        assert!(adsr.next_sample().abs() < 1.0e-6);
    }

    #[test]
    fn span_and_next_sample_share_segment_boundaries() {
        let mut per_sample = envelope(4, 4, 0.5, 4, AdsrCurve::Exponential);
        per_sample.note_on();
        let _attack: Vec<_> = (0..4).map(|_| per_sample.next_sample()).collect();
        let after_attack = per_sample.next_sample();
        let _decay: Vec<_> = (0..3).map(|_| per_sample.next_sample()).collect();
        let decay_last = per_sample.next_sample();
        per_sample.note_off();
        let _release: Vec<_> = (0..4).map(|_| per_sample.next_sample()).collect();

        let mut span = envelope(4, 4, 0.5, 4, AdsrCurve::Exponential);
        span.note_on();
        let (_, attack_end) = span.span(4);
        let (_, decay_end) = span.span(4);
        span.note_off();
        let (_, release_end) = span.span(4);

        assert!((attack_end - after_attack).abs() < 1.0e-6);
        assert!((decay_end - decay_last).abs() < 1.0e-6);
        assert_eq!(span.state, AdsrState::Idle);
        assert!(release_end.abs() < 1.0e-6);
        assert!(per_sample.is_idle());
    }

    #[test]
    fn frames_until_segment_end_tracks_release_remaining() {
        let mut adsr = envelope(0, 0, 1.0, 4, AdsrCurve::Linear);
        adsr.note_on();
        let _ = adsr.next_sample();
        assert_eq!(adsr.frames_until_segment_end(), None);
        adsr.note_off();
        assert_eq!(adsr.frames_until_segment_end(), Some(4));
        let _ = adsr.next_sample();
        assert_eq!(adsr.frames_until_segment_end(), Some(3));
    }

    #[test]
    fn adsr_retrigger_rises_from_current_level_without_zero_drop() {
        let mut adsr = envelope(64, 0, 0.5, 64, AdsrCurve::Linear);
        adsr.note_on();
        for _ in 0..200 {
            let _ = adsr.next_sample();
        }
        assert!((adsr.current_value() - 0.5).abs() < 1.0e-6);

        adsr.retrigger();
        let mut previous = adsr.next_sample();
        assert!(previous >= 0.5);
        for _ in 0..63 {
            let current = adsr.next_sample();
            assert!(current >= previous - 1.0e-6);
            assert!((current - previous).abs() <= 0.02);
            previous = current;
        }
    }

    #[test]
    fn adsr_declick_floor_prevents_step_and_allows_explicit_bypass() {
        let mut definition = crate::definition::tests::definition();
        definition.layers[0].envelope.attack_seconds = 0.0;
        definition.layers[0].envelope.release_seconds = 0.0;

        definition.layers[0].envelope.declick = true;
        let declicked = compiled_layer_envelope(&definition, 48_000.0);
        assert_eq!(declicked.attack_samples, 24);
        assert_eq!(declicked.release_samples, 24);

        definition.layers[0].envelope.declick = false;
        let direct = compiled_layer_envelope(&definition, 48_000.0);
        assert_eq!(direct.attack_samples, 0);
        assert_eq!(direct.release_samples, 0);
    }

    #[test]
    fn adsr_curves_and_decay_depth_db_match_exact_endpoints() {
        for curve in [
            AdsrCurve::Logarithmic,
            AdsrCurve::Linear,
            AdsrCurve::Exponential,
            AdsrCurve::SCurve,
        ] {
            for depth_db in [60.0_f32, 80.0] {
                let k = depth_db * std::f32::consts::LN_10 / 20.0;
                let norm_inv = 1.0 / (1.0 - (-k).exp());
                assert!(curve_rise(0.0, curve, k, norm_inv).abs() < 1.0e-5);
                assert!((curve_rise(1.0, curve, k, norm_inv) - 1.0).abs() < 1.0e-5);
                assert!((curve_fall(0.0, curve, k, norm_inv) - 1.0).abs() < 1.0e-5);
                assert!(curve_fall(1.0, curve, k, norm_inv).abs() < 1.0e-5);
            }
        }

        for depth_db in [60.0_f32, 80.0] {
            let k = depth_db * std::f32::consts::LN_10 / 20.0;
            let norm_inv = 1.0 / (1.0 - (-k).exp());
            let expected = ((-k * 0.5).exp() - (-k).exp()) * norm_inv;
            assert!(
                (curve_fall(0.5, AdsrCurve::Exponential, k, norm_inv) - expected).abs() < 1.0e-4
            );
        }
    }
}
