use crate::compiler::CompiledLimiterProcessor;
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::dsp::{
    ProgramDependentRelease, StereoIntegerDelay, TruePeakChannel, attack_release, db_to_linear,
    level_to_db,
};

use super::ValueSpan;

/// Attack coefficient of the instant limiter attack.
const INSTANT_ATTACK_COEFF: f32 = 0.0;

pub(crate) struct LimiterRuntime {
    true_peak: bool,
    hold_frames: usize,
    release: ProgramDependentRelease,
    envelope_db: f32,
    hold_remaining: usize,
    peak_window: FixedMaxDeque,
    smooth_buf: Vec<f32>,
    smooth_pos: usize,
    smooth_sum: f64,
    delay: StereoIntegerDelay,
    true_peak_left: TruePeakChannel,
    true_peak_right: TruePeakChannel,
}

impl LimiterRuntime {
    pub(crate) fn new(compiled: &CompiledLimiterProcessor) -> Self {
        Self {
            true_peak: compiled.true_peak,
            hold_frames: compiled.hold_frames,
            release: ProgramDependentRelease::new(
                compiled.program_coeff,
                compiled.release_fast_coeff,
                compiled.release_slow_coeff,
            ),
            envelope_db: 0.0,
            hold_remaining: 0,
            peak_window: FixedMaxDeque::new(compiled.lookahead_frames + 1),
            smooth_buf: vec![0.0; compiled.lookahead_frames],
            smooth_pos: 0,
            smooth_sum: 0.0,
            delay: StereoIntegerDelay::new(compiled.latency_frames),
            true_peak_left: TruePeakChannel::new(),
            true_peak_right: TruePeakChannel::new(),
        }
    }

    pub(crate) fn process(
        &mut self,
        ceiling_db: ValueSpan,
        input_gain_db: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let frames = left.len();
        for index in 0..frames {
            let ceiling = ceiling_db.value_at(index, frames);
            let input_gain = input_gain_db.value_at(index, frames);
            let input_gain_linear = db_to_linear(input_gain);
            let pre_left = left[index] * input_gain_linear;
            let pre_right = right[index] * input_gain_linear;
            if !ceiling.is_finite()
                || !input_gain.is_finite()
                || !pre_left.is_finite()
                || !pre_right.is_finite()
            {
                return Err(non_finite());
            }
            let peak = if self.true_peak {
                self.true_peak_left
                    .process_sample(pre_left)
                    .max(self.true_peak_right.process_sample(pre_right))
            } else {
                pre_left.abs().max(pre_right.abs())
            };
            let window_peak = self.peak_window.push_and_max(peak);
            let reduction_db = (level_to_db(window_peak) - ceiling).max(0.0);
            self.release.advance(self.envelope_db);
            let attacking = reduction_db > self.envelope_db;
            if attacking {
                self.hold_remaining = self.hold_frames;
            } else if self.hold_remaining > 0 {
                self.hold_remaining -= 1;
            }
            if attacking || self.hold_remaining == 0 {
                self.envelope_db = attack_release(
                    self.envelope_db,
                    reduction_db,
                    INSTANT_ATTACK_COEFF,
                    self.release.release_coeff(),
                );
            }
            let smoothed_db = self.push_smoothed();
            let gain = db_to_linear(-smoothed_db);
            let (delayed_left, delayed_right) = self.delay.process(pre_left, pre_right);
            let ceiling_linear = db_to_linear(ceiling);
            left[index] = (delayed_left * gain).clamp(-ceiling_linear, ceiling_linear);
            right[index] = (delayed_right * gain).clamp(-ceiling_linear, ceiling_linear);
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.envelope_db = 0.0;
        self.release.reset();
        self.hold_remaining = 0;
        self.peak_window.reset();
        self.smooth_buf.fill(0.0);
        self.smooth_pos = 0;
        self.smooth_sum = 0.0;
        self.delay.reset();
        self.true_peak_left.reset();
        self.true_peak_right.reset();
    }

    fn push_smoothed(&mut self) -> f32 {
        let oldest = f64::from(self.smooth_buf[self.smooth_pos]);
        self.smooth_buf[self.smooth_pos] = self.envelope_db;
        self.smooth_pos = (self.smooth_pos + 1) % self.smooth_buf.len();
        self.smooth_sum += f64::from(self.envelope_db) - oldest;
        if self.smooth_pos == 0 {
            self.smooth_sum = self.smooth_buf.iter().map(|&value| f64::from(value)).sum();
        }
        #[allow(clippy::cast_precision_loss)]
        let frames = self.smooth_buf.len() as f64;
        #[allow(clippy::cast_possible_truncation)]
        {
            (self.smooth_sum / frames).max(0.0) as f32
        }
    }
}

/// Ring buffer whose head always holds the maximum of the last `window_size` values.
struct FixedMaxDeque {
    entries: Vec<(u64, f32)>,
    head: usize,
    len: usize,
    window_size: usize,
    sample_index: u64,
}

impl FixedMaxDeque {
    fn new(window_size: usize) -> Self {
        Self {
            entries: vec![(0, 0.0); window_size],
            head: 0,
            len: 0,
            window_size,
            sample_index: 0,
        }
    }

    fn push_and_max(&mut self, value: f32) -> f32 {
        let current = self.sample_index;
        self.sample_index = self.sample_index.wrapping_add(1);
        let window = self.window_size as u64;
        while self.len > 0 && current.wrapping_sub(self.entries[self.head].0) >= window {
            self.head = (self.head + 1) % self.window_size;
            self.len -= 1;
        }
        while self.len > 0 {
            let back = (self.head + self.len - 1) % self.window_size;
            if self.entries[back].1 <= value {
                self.len -= 1;
            } else {
                break;
            }
        }
        let insert = (self.head + self.len) % self.window_size;
        self.entries[insert] = (current, value);
        self.len += 1;
        self.entries[self.head].1
    }

    fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.sample_index = 0;
    }
}

fn invalid_state() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::InvalidState,
    }
}

fn non_finite() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::NonFinite,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{assert_block_size_and_reset_determinism, sine, span};
    use super::{FixedMaxDeque, LimiterRuntime};
    use crate::analysis::{AudioAnalysisOptions, analyze_rendered_audio};
    use crate::compiler::{CompiledLimiterParameters, CompiledLimiterProcessor};
    use crate::parameter::ParameterHandle;
    use crate::render::RenderedAudio;
    use crate::runtime::dsp::{TRUE_PEAK_GROUP_DELAY_FRAMES, db_to_linear};

    const SAMPLE_RATE: u32 = 48_000;
    const LOOKAHEAD_FRAMES: usize = 120;

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn compiled(true_peak: bool, hold_ms: f32) -> CompiledLimiterProcessor {
        let hold_frames = (hold_ms * SAMPLE_RATE as f32 / 1_000.0).round() as usize;
        CompiledLimiterProcessor {
            lookahead_frames: LOOKAHEAD_FRAMES,
            true_peak,
            latency_frames: LOOKAHEAD_FRAMES
                + if true_peak {
                    TRUE_PEAK_GROUP_DELAY_FRAMES
                } else {
                    0
                },
            hold_frames,
            release_fast_coeff: 0.999,
            release_slow_coeff: 0.999_9,
            program_coeff: 0.999_9,
            parameters: CompiledLimiterParameters {
                ceiling_db: ParameterHandle::new(0),
                input_gain_db: ParameterHandle::new(1),
            },
        }
    }

    fn process(runtime: &mut LimiterRuntime, left: &mut [f32], right: &mut [f32], ceiling_db: f32) {
        runtime
            .process(span(ceiling_db), span(0.0), left, right)
            .expect("limiter processes");
    }

    fn max_db_over_ceiling(ceiling_db: f32, channels: &[Vec<f32>; 2]) -> f32 {
        let audio = RenderedAudio {
            sample_rate: SAMPLE_RATE,
            channels: channels.to_vec(),
        };
        let analysis = analyze_rendered_audio(&audio, AudioAnalysisOptions::default())
            .expect("limited audio analyses");
        analysis
            .level
            .true_peak_dbtp
            .expect("limited tone has a true peak")
            - ceiling_db
    }

    #[test]
    fn true_peak_detection_limits_inter_sample_overshoot() {
        let ceiling_db = -3.0_f32;
        let tone = sine(
            f64::from(SAMPLE_RATE) / 4.0,
            4_096,
            f64::from(SAMPLE_RATE),
            1.0,
            std::f64::consts::FRAC_PI_4,
        );
        let sample_peak = tone
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!((sample_peak - std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-5);
        let mut left = tone.clone();
        let mut right = tone;

        let mut runtime = LimiterRuntime::new(&compiled(true, 2.0));
        process(&mut runtime, &mut left, &mut right, ceiling_db);

        let overshoot = max_db_over_ceiling(ceiling_db, &[left, right]);
        assert!(
            overshoot <= 0.05,
            "true peak exceeded the ceiling by {overshoot} dB"
        );
    }

    #[test]
    fn a_peak_window_reports_the_running_maximum() {
        let mut window = FixedMaxDeque::new(3);
        let maxima: Vec<f32> = [0.2_f32, 0.9, 0.1, 0.3, 0.0]
            .into_iter()
            .map(|value| window.push_and_max(value))
            .collect();
        assert_eq!(maxima, [0.2, 0.9, 0.9, 0.9, 0.3]);

        window.reset();
        assert_eq!(window.push_and_max(0.5), 0.5);
    }

    #[test]
    fn gain_reduction_starts_before_the_peak_reaches_the_output() {
        let ceiling_db = -6.0_f32;
        let ceiling_linear = db_to_linear(ceiling_db);
        let early_impulse = 700;
        let impulse = early_impulse + LOOKAHEAD_FRAMES / 2;
        let mut left = vec![0.0_f32; 2_048];
        left[early_impulse] = 0.2;
        left[impulse] = 1.0;
        let mut right = left.clone();

        let mut runtime = LimiterRuntime::new(&compiled(true, 2.0));
        process(&mut runtime, &mut left, &mut right, ceiling_db);

        let latency = LOOKAHEAD_FRAMES + TRUE_PEAK_GROUP_DELAY_FRAMES;
        let early_gain = left[early_impulse + latency] / 0.2;
        let peak_gain = left[impulse + latency];
        assert!(left.iter().all(|sample| sample.abs() <= ceiling_linear));
        assert!(
            early_gain < 1.0,
            "early gain {early_gain} was not attenuated"
        );
        assert!(
            early_gain > peak_gain,
            "gain did not ramp down before the peak"
        );
        assert!((peak_gain - ceiling_linear).abs() < 1.0e-4);
    }

    #[test]
    fn hold_keeps_the_reduction_after_the_peak_window_expires() {
        let hold_frames = 960;
        let mut runtime = LimiterRuntime::new(&compiled(true, 20.0));
        let mut envelopes = Vec::new();
        for index in 0..4_000 {
            let input = if index == 0 { 1.0_f32 } else { 0.0 };
            let mut left = [input];
            let mut right = [input];
            process(&mut runtime, &mut left, &mut right, -6.0);
            envelopes.push(runtime.envelope_db);
        }
        let held_db = envelopes.iter().copied().fold(0.0_f32, f32::max);
        let plateau = envelopes
            .iter()
            .filter(|value| (**value - held_db).abs() <= 1.0e-6)
            .count();

        assert!(held_db > 1.0, "held {held_db}");
        assert!(
            (hold_frames - 1..=hold_frames + 1).contains(&plateau),
            "plateau {plateau} at {held_db}"
        );
    }

    #[test]
    fn sustained_program_releases_slower_than_a_single_transient() {
        fn release_frames(sustained_frames: usize) -> usize {
            let mut runtime = LimiterRuntime::new(&compiled(true, 0.0));
            let mut reduced = false;
            let mut released = None;
            for index in 0..20_000 {
                let input = if index < sustained_frames {
                    0.8_f32
                } else {
                    0.0
                };
                let mut left = [input];
                let mut right = [input];
                process(&mut runtime, &mut left, &mut right, -6.0);
                if !reduced && runtime.envelope_db > 1.0 {
                    reduced = true;
                } else if reduced && released.is_none() && runtime.envelope_db < 0.5 {
                    released = Some(index);
                }
            }
            released.expect("release completes")
        }

        assert!(release_frames(1) < release_frames(3_000));
    }

    #[test]
    fn block_sizes_and_reset_reproduce_the_same_output() {
        let input = sine(220.0, 1_024, f64::from(SAMPLE_RATE), 1.5, 0.0);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 17, 32, 256],
            0.0,
            |_| LimiterRuntime::new(&compiled(true, 2.0)),
            |runtime, block, _, _| {
                let mut right = block.to_vec();
                process(runtime, block, &mut right, -1.0);
            },
            LimiterRuntime::reset,
        );
    }

    #[test]
    fn process_does_not_allocate() {
        let mut runtime = LimiterRuntime::new(&compiled(true, 2.0));
        let mut left = sine(440.0, 256, f64::from(SAMPLE_RATE), 1.5, 0.0);
        let mut right = left.clone();
        let allocations = crate::test_allocator::count_allocations(|| {
            process(&mut runtime, &mut left, &mut right, -1.0);
        });
        assert_eq!(allocations, 0);
    }
}
