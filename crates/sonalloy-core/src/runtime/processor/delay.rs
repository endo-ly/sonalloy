use crate::compiler::{CompiledDelayProcessor, CompiledDelayTime};
use crate::definition::{DelayFeedbackMode, MAX_DELAY_TAPS};
use crate::process::ProcessError;
use crate::runtime::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader,
};

use super::super::dsp::{OnePoleState, one_pole};
use super::ValueSpan;

const DELAY_TIME_SMOOTHING_SECONDS: f32 = 0.020;
const WOW_HZ: f32 = 0.55;
const FLUTTER_HZ: f32 = 5.3;
const MODULATION_DEPTH_SECONDS: f32 = 0.0015;

pub(crate) struct StereoDelayRuntime {
    left: FractionalDelayLine,
    right: FractionalDelayLine,
    left_reader: FractionalDelayReader,
    right_reader: FractionalDelayReader,
    time: CompiledDelayTime,
    feedback_mode: DelayFeedbackMode,
    taps: Box<[CompiledDelayTapRuntime]>,
    wet_normalization: f32,
    sample_rate: f32,
    resolved_delay_frames: f32,
    initialized: bool,
    smoothing: f32,
    low_pass_coeff: f32,
    high_pass_coeff: f32,
    drive: f32,
    modulation: f32,
    feedback_left: DelayFeedbackFilter,
    feedback_right: DelayFeedbackFilter,
    wow_phase: f32,
    flutter_phase: f32,
}

#[derive(Default)]
struct DelayFeedbackFilter {
    low_pass: OnePoleState,
    high_pass: OnePoleState,
}

impl DelayFeedbackFilter {
    fn process(
        &mut self,
        input: f32,
        low_pass_coeff: f32,
        high_pass_coeff: f32,
    ) -> Result<f32, ProcessError> {
        let low = self.low_pass.process_lp(input, low_pass_coeff);
        ProcessError::finite(self.high_pass.process_hp(low, high_pass_coeff))
    }

    fn reset(&mut self) {
        self.low_pass.reset();
        self.high_pass.reset();
    }
}

struct CompiledDelayTapRuntime {
    time: CompiledDelayTime,
    gain_linear: f32,
    resolved_delay_frames: f32,
}

impl StereoDelayRuntime {
    pub(crate) fn new(compiled: &CompiledDelayProcessor, sample_rate: f32) -> Self {
        Self {
            left: FractionalDelayLine::new(compiled.max_delay_frames),
            right: FractionalDelayLine::new(compiled.max_delay_frames),
            left_reader: FractionalDelayReader::new(DelayInterpolationMode::Cubic),
            right_reader: FractionalDelayReader::new(DelayInterpolationMode::Cubic),
            time: compiled.time,
            feedback_mode: compiled.feedback_mode,
            taps: compiled
                .taps
                .iter()
                .map(|tap| CompiledDelayTapRuntime {
                    time: tap.time,
                    gain_linear: tap.gain_linear,
                    resolved_delay_frames: 0.0,
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            wet_normalization: compiled.wet_normalization,
            sample_rate,
            resolved_delay_frames: 0.0,
            initialized: false,
            #[allow(clippy::cast_possible_truncation)]
            smoothing: (-1.0 / (f64::from(DELAY_TIME_SMOOTHING_SECONDS) * f64::from(sample_rate)))
                .exp() as f32,
            low_pass_coeff: compiled.low_pass_coeff,
            high_pass_coeff: compiled.high_pass_coeff,
            drive: compiled.drive,
            modulation: compiled.modulation,
            feedback_left: DelayFeedbackFilter::default(),
            feedback_right: DelayFeedbackFilter::default(),
            wow_phase: 0.0,
            flutter_phase: 0.0,
        }
    }

    pub(crate) fn process(
        &mut self,
        feedback: ValueSpan,
        mix: ValueSpan,
        tempo_bpm: f64,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() || !tempo_bpm.is_finite() || tempo_bpm <= 0.0 {
            return Err(ProcessError::invalid_state());
        }
        let target_delay = self.resolve_time(self.time, tempo_bpm)?;
        let mut tap_targets = [0.0; MAX_DELAY_TAPS];
        for (target, tap) in tap_targets.iter_mut().zip(&self.taps) {
            *target = self.resolve_time(tap.time, tempo_bpm)?;
        }
        if !self.initialized {
            self.resolved_delay_frames = target_delay;
            for (tap, target) in self.taps.iter_mut().zip(tap_targets) {
                tap.resolved_delay_frames = target;
            }
            self.initialized = true;
        }
        let modulation_scale = MODULATION_DEPTH_SECONDS * self.sample_rate * self.modulation;
        for index in 0..left.len() {
            let current_feedback = feedback.value_at(index, left.len()).clamp(0.0, 0.95);
            let current_mix = mix.value_at(index, left.len());
            if !current_feedback.is_finite()
                || !current_mix.is_finite()
                || !left[index].is_finite()
                || !right[index].is_finite()
            {
                return Err(ProcessError::non_finite());
            }
            self.resolved_delay_frames =
                one_pole(self.resolved_delay_frames, target_delay, self.smoothing);
            for (tap, target) in self.taps.iter_mut().zip(tap_targets) {
                tap.resolved_delay_frames =
                    one_pole(tap.resolved_delay_frames, target, self.smoothing);
            }
            let (modulation_left, modulation_right) = self.modulation_offsets(modulation_scale);
            let max_delay = max_delay_frames(&self.left);
            let primary_left = read_clamped(
                &self.left,
                &mut self.left_reader,
                self.resolved_delay_frames,
                modulation_left,
                max_delay,
            )?;
            let primary_right = read_clamped(
                &self.right,
                &mut self.right_reader,
                self.resolved_delay_frames,
                modulation_right,
                max_delay,
            )?;
            let (wet_left, wet_right) = self.sum_taps(
                primary_left,
                primary_right,
                modulation_left,
                modulation_right,
                max_delay,
            )?;
            let shaped_left = self.feedback_left.process(
                primary_left,
                self.low_pass_coeff,
                self.high_pass_coeff,
            )?;
            let shaped_right = self.feedback_right.process(
                primary_right,
                self.low_pass_coeff,
                self.high_pass_coeff,
            )?;
            let saturated_left = saturate_feedback(shaped_left * current_feedback, self.drive);
            let saturated_right = saturate_feedback(shaped_right * current_feedback, self.drive);
            let (write_left, write_right) = match self.feedback_mode {
                DelayFeedbackMode::Stereo => {
                    (left[index] + saturated_left, right[index] + saturated_right)
                }
                DelayFeedbackMode::PingPong => (
                    f32::midpoint(left[index], right[index]) + saturated_right,
                    saturated_left,
                ),
            };
            self.left.write(write_left)?;
            self.right.write(write_right)?;
            left[index] =
                left[index] * (1.0 - current_mix) + wet_left * self.wet_normalization * current_mix;
            right[index] = right[index] * (1.0 - current_mix)
                + wet_right * self.wet_normalization * current_mix;
            self.wow_phase = (self.wow_phase + WOW_HZ / self.sample_rate).fract();
            self.flutter_phase = (self.flutter_phase + FLUTTER_HZ / self.sample_rate).fract();
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(ProcessError::non_finite());
            }
        }
        Ok(())
    }

    fn modulation_offsets(&self, scale: f32) -> (f32, f32) {
        if self.modulation <= 0.0 {
            return (0.0, 0.0);
        }
        let (wow_sin, wow_cos) = (std::f32::consts::TAU * self.wow_phase).sin_cos();
        let (flutter_sin, flutter_cos) = (std::f32::consts::TAU * self.flutter_phase).sin_cos();
        (
            (0.75 * wow_sin + 0.25 * flutter_sin) * scale,
            (0.75 * wow_cos + 0.25 * flutter_cos) * scale,
        )
    }

    fn sum_taps(
        &mut self,
        mut wet_left: f32,
        mut wet_right: f32,
        modulation_left: f32,
        modulation_right: f32,
        max_delay: f32,
    ) -> Result<(f32, f32), ProcessError> {
        for tap in &self.taps {
            wet_left += read_clamped(
                &self.left,
                &mut self.left_reader,
                tap.resolved_delay_frames,
                modulation_left,
                max_delay,
            )? * tap.gain_linear;
            wet_right += read_clamped(
                &self.right,
                &mut self.right_reader,
                tap.resolved_delay_frames,
                modulation_right,
                max_delay,
            )? * tap.gain_linear;
        }
        Ok((wet_left, wet_right))
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.left_reader.reset();
        self.right_reader.reset();
        self.resolved_delay_frames = 0.0;
        for tap in &mut self.taps {
            tap.resolved_delay_frames = 0.0;
        }
        self.initialized = false;
        self.feedback_left.reset();
        self.feedback_right.reset();
        self.wow_phase = 0.0;
        self.flutter_phase = 0.0;
    }

    fn resolve_time(&self, time: CompiledDelayTime, tempo_bpm: f64) -> Result<f32, ProcessError> {
        let seconds = match time {
            CompiledDelayTime::Seconds(seconds) => seconds,
            CompiledDelayTime::Beats(beats) => beats * 60.0 / tempo_bpm,
        };
        let maximum = f64::from(max_delay_frames(&self.left));
        #[allow(clippy::cast_possible_truncation)]
        let frames = (seconds * f64::from(self.sample_rate)).clamp(1.0, maximum) as f32;
        if frames.is_finite() {
            Ok(frames)
        } else {
            Err(ProcessError::invalid_state())
        }
    }
}

fn max_delay_frames(line: &FractionalDelayLine) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    {
        line.capacity().saturating_sub(3) as f32
    }
}

fn read_clamped(
    line: &FractionalDelayLine,
    reader: &mut FractionalDelayReader,
    delay_frames: f32,
    modulation: f32,
    maximum: f32,
) -> Result<f32, ProcessError> {
    line.read_with(reader, (delay_frames + modulation).clamp(1.0, maximum))
}

fn saturate_feedback(input: f32, drive: f32) -> f32 {
    if drive <= 1.0e-6 {
        2.0 * (input * 0.5).tanh()
    } else {
        let drive = 1.0 + 3.0 * drive;
        (drive * input).tanh() / drive.tanh()
    }
}

#[cfg(test)]
mod tests {
    use super::StereoDelayRuntime;
    use crate::compiler::{CompiledDelayProcessor, CompiledDelayTap, CompiledDelayTime};
    use crate::definition::DelayFeedbackMode;
    use crate::parameter::ParameterHandle;
    use crate::runtime::dsp::one_pole_coeff;

    use super::super::test_support::span;

    fn compiled(mode: DelayFeedbackMode, time: CompiledDelayTime) -> CompiledDelayProcessor {
        CompiledDelayProcessor {
            time,
            feedback_mode: mode,
            taps: Box::new([]),
            max_delay_frames: 1_024,
            wet_normalization: 1.0,
            low_pass_coeff: one_pole_coeff(12_000.0, 48_000.0),
            high_pass_coeff: one_pole_coeff(80.0, 48_000.0),
            drive: 0.0,
            modulation: 0.0,
            feedback: ParameterHandle::new(0),
            mix: ParameterHandle::new(1),
        }
    }

    fn sine(frequency: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                phase.sin() * 0.5
            })
            .collect()
    }

    #[test]
    fn ping_pong_alternates_channels_from_a_mono_input() {
        let mut runtime = StereoDelayRuntime::new(
            &compiled(
                DelayFeedbackMode::PingPong,
                CompiledDelayTime::Seconds(0.003),
            ),
            48_000.0,
        );
        let mut left = vec![0.0; 600];
        let mut right = vec![0.0; 600];
        left[0] = 1.0;
        runtime
            .process(span(0.9), span(1.0), 120.0, &mut left, &mut right)
            .expect("ping-pong delay processes");
        assert!(left[144].abs() > 10.0 * right[144].abs());
        assert!(right[288].abs() > 10.0 * left[288].abs());
    }

    #[test]
    fn tempo_changes_glide_every_delay_tap_with_the_time_constant() {
        let mut definition = compiled(DelayFeedbackMode::Stereo, CompiledDelayTime::Beats(0.25));
        definition.max_delay_frames = 16_000;
        definition.taps = vec![CompiledDelayTap {
            time: CompiledDelayTime::Beats(0.125),
            gain_linear: 0.5,
        }]
        .into_boxed_slice();
        let mut runtime = StereoDelayRuntime::new(&definition, 48_000.0);
        let mut left = sine(440.0, 48_000);
        let mut right = sine(660.0, 48_000);
        runtime
            .process(span(0.5), span(0.5), 120.0, &mut left[..1], &mut right[..1])
            .expect("first tempo block processes");
        let (primary_before, tap_before) = (6_000.0, 3_000.0);
        assert!((runtime.resolved_delay_frames - primary_before).abs() < 1.0e-3);

        runtime
            .process(
                span(0.5),
                span(0.5),
                60.0,
                &mut left[1..2],
                &mut right[1..2],
            )
            .expect("tempo change processes");
        let primary_step = (runtime.resolved_delay_frames - primary_before) / primary_before;
        let tap_step = (runtime.taps[0].resolved_delay_frames - tap_before) / tap_before;
        assert!(
            primary_step > 0.0 && primary_step < 0.01,
            "primary step {primary_step}"
        );
        assert!(tap_step > 0.0 && tap_step < 0.01, "tap step {tap_step}");

        runtime
            .process(span(0.5), span(0.5), 60.0, &mut left[2..], &mut right[2..])
            .expect("settling block processes");
        assert!((runtime.resolved_delay_frames - 2.0 * primary_before).abs() < 1.0);
        assert!((runtime.taps[0].resolved_delay_frames - 2.0 * tap_before).abs() < 1.0);
    }

    #[test]
    fn modulation_and_drive_stay_finite_and_partition_independent() {
        let mut whole = StereoDelayRuntime::new(
            &compiled(DelayFeedbackMode::Stereo, CompiledDelayTime::Seconds(0.02)),
            48_000.0,
        );
        whole.drive = 1.0;
        whole.modulation = 1.0;
        let mut whole_left = sine(440.0, 4_096);
        let mut whole_right = sine(660.0, 4_096);
        whole
            .process(
                span(0.8),
                span(0.7),
                120.0,
                &mut whole_left,
                &mut whole_right,
            )
            .expect("modulated delay processes");
        assert!(
            whole_left
                .iter()
                .chain(&whole_right)
                .all(|sample| sample.is_finite())
        );

        for chunk in [1, 17, 32, 256] {
            let mut split = StereoDelayRuntime::new(
                &compiled(DelayFeedbackMode::Stereo, CompiledDelayTime::Seconds(0.02)),
                48_000.0,
            );
            split.drive = 1.0;
            split.modulation = 1.0;
            let mut split_left = sine(440.0, 4_096);
            let mut split_right = sine(660.0, 4_096);
            for (left, right) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
            {
                split
                    .process(span(0.8), span(0.7), 120.0, left, right)
                    .expect("split delay processes");
            }
            assert!(
                whole_left
                    .iter()
                    .zip(&split_left)
                    .chain(whole_right.iter().zip(&split_right))
                    .all(|(whole, split)| (whole - split).abs() < 1.0e-6),
                "chunk {chunk} differs"
            );
        }
    }

    #[test]
    fn reset_reproduces_the_same_output() {
        let compiled = compiled(DelayFeedbackMode::Stereo, CompiledDelayTime::Seconds(0.02));
        let mut runtime = StereoDelayRuntime::new(&compiled, 48_000.0);
        let mut first_left = sine(440.0, 2_048);
        let mut first_right = sine(660.0, 2_048);
        runtime
            .process(
                span(0.7),
                span(0.6),
                120.0,
                &mut first_left,
                &mut first_right,
            )
            .expect("delay processes");
        runtime.reset();
        let mut second_left = sine(440.0, 2_048);
        let mut second_right = sine(660.0, 2_048);
        runtime
            .process(
                span(0.7),
                span(0.6),
                120.0,
                &mut second_left,
                &mut second_right,
            )
            .expect("reset delay processes");
        assert_eq!(first_left, second_left);
        assert_eq!(first_right, second_right);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime = StereoDelayRuntime::new(
            &compiled(DelayFeedbackMode::Stereo, CompiledDelayTime::Seconds(0.02)),
            48_000.0,
        );
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        runtime
            .process(span(0.7), span(0.6), 120.0, &mut left, &mut right)
            .expect("delay processes");
        let allocations = crate::test_allocator::count_allocations(|| {
            runtime
                .process(span(0.7), span(0.6), 120.0, &mut left, &mut right)
                .expect("realtime delay processes");
        });
        assert_eq!(allocations, 0);
    }
}
