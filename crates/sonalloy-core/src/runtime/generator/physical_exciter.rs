use crate::compiler::{CompiledPhysicalExciter, PHYSICAL_FREQUENCY_LIMIT_RATIO};
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::dsp::{DcBlocker, MonoIntegerDelay, db_to_linear};
use super::super::random::{bipolar_f32, splitmix64_finalizer};

const STREAM_PHYSICAL_EXCITER: u64 = 0x7068_7973_6963_0001;
pub(super) const PHYSICAL_EXCITER_GAIN: f32 = 0.25;
pub(super) const PHYSICAL_MIN_CUTOFF_HZ: f32 = 200.0;
pub(super) const PHYSICAL_MAX_CUTOFF_HZ: f32 = 18_000.0;
pub(super) const MIN_PHYSICAL_FREQUENCY_HZ: f32 = 4.0;
const EXCITER_DC_BLOCK_HZ: f64 = 20.0;
const MAX_PICK_POSITION: f64 = 0.5;

#[allow(clippy::cast_possible_truncation)]
pub(super) fn physical_max_cutoff(sample_rate: f32) -> f32 {
    PHYSICAL_MAX_CUTOFF_HZ.min(sample_rate * PHYSICAL_FREQUENCY_LIMIT_RATIO as f32)
}

pub(super) fn valid_physical_frequency(frequency: f32, maximum: f32) -> bool {
    frequency.is_finite() && (MIN_PHYSICAL_FREQUENCY_HZ..=maximum).contains(&frequency)
}

/// Geometric brightness mapping shared by the exciter models.
fn brightness_cutoff(brightness: f32, sample_rate: f32) -> f32 {
    let maximum = physical_max_cutoff(sample_rate).max(PHYSICAL_MIN_CUTOFF_HZ);
    PHYSICAL_MIN_CUTOFF_HZ * (maximum / PHYSICAL_MIN_CUTOFF_HZ).powf(brightness)
}

pub(crate) struct PhysicalExciterRuntime {
    definition: CompiledPhysicalExciter,
    layer_hash: u64,
    sample_rate: f32,
    excitation_frames: usize,
    envelope_coefficient: f32,
    lowpass_coefficient: f32,
    frame: usize,
    envelope: f32,
    lowpass_state: f32,
    random_state: u64,
    dc_blocker: DcBlocker,
    pick_comb: MonoIntegerDelay,
    pick_delay: Option<usize>,
}

impl PhysicalExciterRuntime {
    pub(super) fn new(
        definition: CompiledPhysicalExciter,
        layer_hash: u64,
        sample_rate: f64,
    ) -> Result<Self, ProcessError> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(ProcessError::InvalidSampleRate);
        }
        #[allow(clippy::cast_possible_truncation)]
        let sample_rate_f32 = sample_rate as f32;
        Ok(Self {
            definition,
            layer_hash,
            sample_rate: sample_rate_f32,
            excitation_frames: 1,
            envelope_coefficient: 1.0,
            lowpass_coefficient: 0.0,
            frame: 0,
            envelope: 1.0,
            lowpass_state: 0.0,
            random_state: 0,
            dc_blocker: DcBlocker::new(sample_rate, EXCITER_DC_BLOCK_HZ),
            pick_comb: MonoIntegerDelay::new(max_pick_delay_frames(f64::from(sample_rate_f32))),
            pick_delay: None,
        })
    }

    /// Start one note with velocity-dependent excitation and a pick-position comb delay.
    ///
    /// `velocity` is normalized to the inclusive zero-to-one range by the voice.
    pub(super) fn start(&mut self, note_id: u64, velocity: f32, pick_delay_frames: Option<usize>) {
        let duration_seconds = match self.definition {
            CompiledPhysicalExciter::Impulse => 0.0,
            CompiledPhysicalExciter::NoiseBurst {
                duration_seconds, ..
            } => duration_seconds,
            CompiledPhysicalExciter::Hammer {
                duration_seconds, ..
            } => duration_seconds * (1.4 - 0.8 * velocity),
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let excitation_frames = if matches!(self.definition, CompiledPhysicalExciter::Impulse) {
            1
        } else {
            let frames = (f64::from(duration_seconds) * f64::from(self.sample_rate)).round();
            frames.max(1.0) as usize
        };
        let brightness = match self.definition {
            CompiledPhysicalExciter::Impulse => 1.0,
            CompiledPhysicalExciter::NoiseBurst { brightness, .. } => brightness,
            CompiledPhysicalExciter::Hammer { brightness, .. } => {
                brightness * (0.35 + 0.65 * velocity)
            }
        };
        let cutoff = brightness_cutoff(brightness, self.sample_rate);
        let envelope_coefficient = if excitation_frames <= 1 {
            1.0
        } else {
            #[allow(clippy::cast_precision_loss)]
            let duration_frames = excitation_frames as f32;
            db_to_linear(-60.0 / duration_frames)
        };
        self.excitation_frames = excitation_frames;
        self.envelope_coefficient = envelope_coefficient;
        self.lowpass_coefficient = (-std::f32::consts::TAU * cutoff / self.sample_rate).exp();
        self.frame = 0;
        self.envelope = 1.0;
        self.lowpass_state = 0.0;
        self.random_state = match self.definition {
            CompiledPhysicalExciter::Impulse | CompiledPhysicalExciter::Hammer { .. } => 0,
            CompiledPhysicalExciter::NoiseBurst { seed, .. } => {
                splitmix64_finalizer(seed ^ self.layer_hash ^ note_id ^ STREAM_PHYSICAL_EXCITER)
            }
        };
        self.dc_blocker.reset();
        self.pick_comb.reset();
        self.pick_delay = pick_delay_frames;
    }

    pub(super) fn render(&mut self, frames: usize, output: &mut [f32]) -> Result<(), ProcessError> {
        if output.len() < frames || !self.sample_rate.is_finite() || self.sample_rate <= 0.0 {
            return Err(ProcessError::ProcessorFailure {
                kind: ProcessorFailureKind::InvalidState,
            });
        }
        for sample in &mut output[..frames] {
            let excitation = if self.frame >= self.excitation_frames {
                0.0
            } else {
                self.excitation_sample()
            };
            self.frame = self.frame.saturating_add(1);
            let blocked = self.dc_blocker.process(excitation);
            let combined = match self.pick_delay {
                Some(delay) => blocked - self.pick_comb.process(blocked, delay),
                None => blocked,
            };
            *sample = combined * PHYSICAL_EXCITER_GAIN;
            if !sample.is_finite() {
                return Err(ProcessError::ProcessorFailure {
                    kind: ProcessorFailureKind::NonFinite,
                });
            }
        }
        Ok(())
    }

    #[allow(clippy::cast_precision_loss)]
    fn excitation_sample(&mut self) -> f32 {
        match self.definition {
            CompiledPhysicalExciter::Impulse => {
                if self.frame == 0 {
                    1.0
                } else {
                    0.0
                }
            }
            CompiledPhysicalExciter::NoiseBurst { .. } => {
                self.random_state = self.random_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let white = bipolar_f32(splitmix64_finalizer(self.random_state));
                self.lowpass_state = self
                    .lowpass_coefficient
                    .mul_add(self.lowpass_state, (1.0 - self.lowpass_coefficient) * white);
                let value = self.lowpass_state * self.envelope;
                self.envelope *= self.envelope_coefficient;
                value
            }
            CompiledPhysicalExciter::Hammer {
                asymmetry: peak, ..
            } => {
                let position = self.frame as f32 / self.excitation_frames as f32;
                self.lowpass_state = self.lowpass_coefficient.mul_add(
                    self.lowpass_state,
                    (1.0 - self.lowpass_coefficient) * hammer_pulse(position, peak),
                );
                self.lowpass_state
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.frame = 0;
        self.envelope = 1.0;
        self.lowpass_state = 0.0;
        self.random_state = 0;
        self.dc_blocker.reset();
        self.pick_comb.reset();
        self.pick_delay = None;
    }
}

fn hammer_pulse(position: f32, peak: f32) -> f32 {
    if position < peak {
        f32::midpoint(1.0, -(std::f32::consts::PI * position / peak).cos())
    } else if position <= 1.0 {
        f32::midpoint(
            1.0,
            (std::f32::consts::PI * (position - peak) / (1.0 - peak)).cos(),
        )
    } else {
        0.0
    }
}

/// Pick-position comb delay in frames for one string length and open frequency.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn pick_delay_frames(pick_position: f32, sample_rate: f32, frequency: f32) -> usize {
    ((f64::from(pick_position) * f64::from(sample_rate) / f64::from(frequency)).round() as usize)
        .max(1)
}

/// Largest pick delay the comb buffer must hold.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn max_pick_delay_frames(sample_rate: f64) -> usize {
    (MAX_PICK_POSITION * sample_rate / f64::from(MIN_PHYSICAL_FREQUENCY_HZ)).ceil() as usize + 1
}

#[cfg(test)]
mod tests {
    use super::{
        PHYSICAL_EXCITER_GAIN, PhysicalExciterRuntime, hammer_pulse, max_pick_delay_frames,
        pick_delay_frames,
    };
    use crate::compiler::CompiledPhysicalExciter;

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn asymmetric_hammer_peaks_at_the_requested_position() {
        let peak = 0.3_f32;
        assert!(hammer_pulse(0.0, peak).abs() < 1.0e-6);
        assert!((hammer_pulse(peak, peak) - 1.0).abs() < 1.0e-6);
        assert!(hammer_pulse(1.0, peak).abs() < 1.0e-6);
        let mut maximum = (0.0_f32, 0.0_f32);
        for index in 0..=100 {
            let position = index as f32 / 100.0;
            let value = hammer_pulse(position, peak);
            if value > maximum.1 {
                maximum = (position, value);
            }
        }
        assert!((maximum.0 - peak).abs() <= 0.01);
    }

    #[test]
    fn hammer_velocity_shortens_and_brightens_the_pulse() {
        let definition = CompiledPhysicalExciter::Hammer {
            duration_seconds: 0.02,
            brightness: 0.5,
            asymmetry: 0.3,
        };
        let mut soft = PhysicalExciterRuntime::new(definition, 7, 48_000.0).expect("exciter");
        soft.start(3, 0.2, None);
        let mut loud = PhysicalExciterRuntime::new(definition, 7, 48_000.0).expect("exciter");
        loud.start(3, 1.0, None);
        assert!(loud.excitation_frames < soft.excitation_frames);
        assert!(loud.lowpass_coefficient < soft.lowpass_coefficient);
    }

    #[test]
    fn pick_delay_is_not_truncated_at_low_frequencies() {
        assert_eq!(pick_delay_frames(0.5, 192_000.0, 4.0), 24_000);
        assert!(max_pick_delay_frames(192_000.0) > 24_000);
    }

    #[test]
    fn pick_comb_emits_the_inverted_echo_after_excitation() {
        let mut exciter =
            PhysicalExciterRuntime::new(CompiledPhysicalExciter::Impulse, 7, 48_000.0)
                .expect("exciter");
        exciter.start(3, 1.0, Some(1));
        let mut output = [0.0; 8];
        exciter.render(8, &mut output).expect("render");
        assert!((output[0] - PHYSICAL_EXCITER_GAIN).abs() < 1.0e-3);
        assert!((output[1] + PHYSICAL_EXCITER_GAIN).abs() < 1.0e-3);
        let tail: f32 = output[2..].iter().map(|sample| sample.abs()).sum();
        assert!(tail < 1.0e-4);
    }

    #[test]
    fn noise_burst_ends_after_its_duration() {
        let definition = CompiledPhysicalExciter::NoiseBurst {
            duration_seconds: 0.01,
            brightness: 0.5,
            seed: 11,
        };
        let mut exciter = PhysicalExciterRuntime::new(definition, 7, 48_000.0).expect("exciter");
        exciter.start(3, 1.0, None);
        let mut output = vec![0.0; 8_192];
        exciter.render(8_192, &mut output).expect("render");
        assert!(output[6_000..].iter().all(|sample| sample.abs() < 1.0e-5));
    }

    #[test]
    fn exciter_render_is_finite_and_note_deterministic() {
        let definition = CompiledPhysicalExciter::NoiseBurst {
            duration_seconds: 0.01,
            brightness: 0.5,
            seed: 11,
        };
        let mut first = PhysicalExciterRuntime::new(definition, 7, 48_000.0).expect("exciter");
        first.start(3, 1.0, None);
        let mut first_output = [0.0; 512];
        first.render(512, &mut first_output).expect("render");
        let mut second = PhysicalExciterRuntime::new(definition, 7, 48_000.0).expect("exciter");
        second.start(3, 1.0, None);
        let mut second_output = [0.0; 512];
        second.render(512, &mut second_output).expect("render");
        assert_eq!(
            first_output
                .iter()
                .map(|sample| sample.to_bits())
                .collect::<Vec<_>>(),
            second_output
                .iter()
                .map(|sample| sample.to_bits())
                .collect::<Vec<_>>(),
        );
        assert!(first_output.iter().all(|sample| sample.is_finite()));
    }
}
