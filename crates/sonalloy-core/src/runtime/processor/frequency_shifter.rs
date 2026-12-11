use crate::definition::FrequencyShifterStereoMode;
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::dsp::DcBlocker;

use super::ValueSpan;

#[allow(clippy::excessive_precision)]
const PATH_A_COEFFICIENTS: [f64; 4] = [
    0.185_899_897_771_386_10,
    0.777_642_351_083_718_26,
    0.961_155_971_603_031_68,
    0.994_142_268_610_002_32,
];
#[allow(clippy::excessive_precision)]
const PATH_B_COEFFICIENTS: [f64; 4] = [
    0.528_742_574_478_977_32,
    0.904_994_117_659_679_19,
    0.984_506_367_120_116_74,
    0.998_499_886_137_107_50,
];

pub(crate) struct FrequencyShifterRuntime {
    sample_rate: f32,
    stereo_mode: FrequencyShifterStereoMode,
    left: FrequencyShifterChannel,
    right: FrequencyShifterChannel,
    phase: f64,
    left_dc_blocker: DcBlocker,
    right_dc_blocker: DcBlocker,
}

struct FrequencyShifterChannel {
    in_phase: [AllPassSection; 4],
    quadrature: [AllPassSection; 4],
    quadrature_delay: f64,
}

#[derive(Default)]
struct AllPassSection {
    coefficient: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl FrequencyShifterChannel {
    fn new() -> Self {
        Self {
            in_phase: std::array::from_fn(|index| AllPassSection::new(PATH_A_COEFFICIENTS[index])),
            quadrature: std::array::from_fn(|index| {
                AllPassSection::new(PATH_B_COEFFICIENTS[index])
            }),
            quadrature_delay: 0.0,
        }
    }

    fn process(&mut self, input: f64) -> (f64, f64) {
        let mut in_phase = input;
        for section in &mut self.in_phase {
            in_phase = section.process(in_phase);
        }
        let mut quadrature = input;
        for section in &mut self.quadrature {
            quadrature = section.process(quadrature);
        }
        let delayed = self.quadrature_delay;
        self.quadrature_delay = quadrature;
        (in_phase, delayed)
    }

    fn reset(&mut self) {
        for section in &mut self.in_phase {
            section.reset();
        }
        for section in &mut self.quadrature {
            section.reset();
        }
        self.quadrature_delay = 0.0;
    }
}

impl AllPassSection {
    fn new(coefficient: f64) -> Self {
        Self {
            coefficient,
            ..Self::default()
        }
    }

    fn process(&mut self, input: f64) -> f64 {
        let output = self.coefficient * (self.y2 - input) + self.x2;
        self.x2 = self.x1;
        self.x1 = input;
        self.y2 = self.y1;
        self.y1 = output;
        output
    }

    fn reset(&mut self) {
        *self = Self {
            coefficient: self.coefficient,
            ..Self::default()
        };
    }
}

impl FrequencyShifterRuntime {
    pub(crate) fn new(
        stereo_mode: FrequencyShifterStereoMode,
        sample_rate: f32,
    ) -> Result<Self, ProcessError> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(invalid_state());
        }
        Ok(Self {
            sample_rate,
            stereo_mode,
            left: FrequencyShifterChannel::new(),
            right: FrequencyShifterChannel::new(),
            phase: 0.0,
            left_dc_blocker: DcBlocker::new(f64::from(sample_rate), 15.0),
            right_dc_blocker: DcBlocker::new(f64::from(sample_rate), 15.0),
        })
    }

    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn process(
        &mut self,
        shift_hz: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let shift = shift_hz.value_at(index, left.len());
            let mix = mix.value_at(index, left.len());
            if !shift.is_finite() || !mix.is_finite() {
                return Err(non_finite());
            }
            let input_left = left[index];
            let input_right = right[index];
            if !input_left.is_finite() || !input_right.is_finite() {
                return Err(non_finite());
            }
            let (in_phase_left, quadrature_left) = self.left.process(f64::from(input_left));
            let (in_phase_right, quadrature_right) = self.right.process(f64::from(input_right));
            let (sine, cosine) = (std::f64::consts::TAU * self.phase).sin_cos();
            let shifted_left = (in_phase_left * cosine - quadrature_left * sine) as f32;
            let shifted_right = match self.stereo_mode {
                FrequencyShifterStereoMode::Linked => {
                    (in_phase_right * cosine - quadrature_right * sine) as f32
                }
                FrequencyShifterStereoMode::Opposite => {
                    (in_phase_right * cosine + quadrature_right * sine) as f32
                }
            };
            let blocked_left = self.left_dc_blocker.process(shifted_left);
            let blocked_right = self.right_dc_blocker.process(shifted_right);
            left[index] = input_left * (1.0 - mix) + blocked_left * mix;
            right[index] = input_right * (1.0 - mix) + blocked_right * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            self.phase =
                (self.phase + f64::from(shift) / f64::from(self.sample_rate)).rem_euclid(1.0);
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.phase = 0.0;
        self.left_dc_blocker.reset();
        self.right_dc_blocker.reset();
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
    use super::FrequencyShifterRuntime;
    use crate::definition::FrequencyShifterStereoMode;
    use crate::runtime::modulation::ValueSpan;

    const SAMPLE_RATE: f32 = 48_000.0;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn sine(frequency: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / SAMPLE_RATE;
                phase.sin()
            })
            .collect()
    }

    fn energy_at_frequency(samples: &[f32], frequency: f32) -> f32 {
        let slice = &samples[8_192..];
        let omega = std::f32::consts::TAU * frequency / SAMPLE_RATE;
        let (sine, cosine) = omega.sin_cos();
        let (mut oscillator_sine, mut oscillator_cosine) = (0.0_f32, 1.0_f32);
        let mut real = 0.0;
        let mut imaginary = 0.0;
        for sample in slice {
            real += *sample * oscillator_cosine;
            imaginary -= *sample * oscillator_sine;
            let next_cosine = oscillator_cosine * cosine - oscillator_sine * sine;
            oscillator_sine = oscillator_sine * cosine + oscillator_cosine * sine;
            oscillator_cosine = next_cosine;
        }
        #[allow(clippy::cast_precision_loss)]
        let length = slice.len() as f32;
        (real * real + imaginary * imaginary).sqrt() / length
    }

    fn render(input: &[f32], shift: f32, mode: FrequencyShifterStereoMode) -> (Vec<f32>, Vec<f32>) {
        let mut runtime =
            FrequencyShifterRuntime::new(mode, SAMPLE_RATE).expect("frequency shifter prepares");
        let mut left = input.to_vec();
        let mut right = input.to_vec();
        runtime
            .process(span(shift), span(1.0), &mut left, &mut right)
            .expect("frequency shifter processes");
        (left, right)
    }

    #[test]
    fn impulse_response_starts_at_zero_latency() {
        let mut runtime =
            FrequencyShifterRuntime::new(FrequencyShifterStereoMode::Linked, SAMPLE_RATE)
                .expect("frequency shifter prepares");
        let mut left = vec![0.0; 256];
        let mut right = vec![0.0; 256];
        left[0] = 1.0;
        runtime
            .process(span(0.0), span(1.0), &mut left, &mut right)
            .expect("frequency shifter processes");
        let first = left.iter().position(|sample| sample.abs() > 1.0e-9);
        assert_eq!(first, Some(0));
    }

    #[test]
    fn image_rejection_meets_the_phase_difference_contract() {
        for (input_hz, shift_hz, desired_hz, image_hz, minimum_db) in [
            (80.0_f32, 30.0_f32, 110.0_f32, 50.0_f32, 40.0_f32),
            (1_000.0, 400.0, 1_400.0, 600.0, 48.0),
        ] {
            let input = sine(input_hz, 32_768);
            let (left, _) = render(&input, shift_hz, FrequencyShifterStereoMode::Linked);
            let desired = energy_at_frequency(&left, desired_hz);
            let image = energy_at_frequency(&left, image_hz);
            let rejection_db = 20.0 * (desired / image).log10();
            assert!(
                rejection_db >= minimum_db,
                "{input_hz} Hz input: rejection={rejection_db} dB"
            );
        }
    }

    #[test]
    fn dc_blocker_removes_the_shifted_mean() {
        let mut runtime =
            FrequencyShifterRuntime::new(FrequencyShifterStereoMode::Linked, SAMPLE_RATE)
                .expect("frequency shifter prepares");
        let mut left = vec![1.0; 48_000];
        let mut right = vec![1.0; 48_000];
        runtime
            .process(span(0.0), span(1.0), &mut left, &mut right)
            .expect("frequency shifter processes");
        let mean = left[24_000..]
            .iter()
            .map(|sample| sample.abs())
            .sum::<f32>()
            / 24_000.0;
        assert!(mean < 1.0e-3, "mean={mean}");
    }

    #[test]
    fn opposite_mode_places_the_sidebands_on_opposite_sides() {
        let input = sine(1_000.0, 32_768);
        let (left, right) = render(&input, 400.0, FrequencyShifterStereoMode::Opposite);
        let left_desired = energy_at_frequency(&left, 1_400.0);
        let right_desired = energy_at_frequency(&right, 600.0);
        let left_image = energy_at_frequency(&left, 600.0);
        let right_image = energy_at_frequency(&right, 1_400.0);
        assert!(left_desired > left_image * 10.0);
        assert!(right_desired > right_image * 10.0);
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let input = sine(440.0, 4_096);
        let mut whole =
            FrequencyShifterRuntime::new(FrequencyShifterStereoMode::Linked, SAMPLE_RATE)
                .expect("frequency shifter prepares");
        let mut whole_left = input.clone();
        let mut whole_right = input.clone();
        whole
            .process(span(37.0), span(0.8), &mut whole_left, &mut whole_right)
            .expect("frequency shifter processes");

        for chunk in [1, 17, 32, 256] {
            let mut split =
                FrequencyShifterRuntime::new(FrequencyShifterStereoMode::Linked, SAMPLE_RATE)
                    .expect("frequency shifter prepares");
            let mut split_left = input.clone();
            let mut split_right = input.clone();
            for (left, right) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
            {
                split
                    .process(span(37.0), span(0.8), left, right)
                    .expect("split frequency shifter processes");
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

        whole.reset();
        let mut reset_left = input.clone();
        let mut reset_right = input;
        whole
            .process(span(37.0), span(0.8), &mut reset_left, &mut reset_right)
            .expect("reset frequency shifter processes");
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime =
            FrequencyShifterRuntime::new(FrequencyShifterStereoMode::Linked, SAMPLE_RATE)
                .expect("frequency shifter prepares");
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        runtime
            .process(span(100.0), span(1.0), &mut left, &mut right)
            .expect("frequency shifter processes");
        let allocations = crate::test_allocator::count_allocations(|| {
            runtime
                .process(span(100.0), span(1.0), &mut left, &mut right)
                .expect("realtime frequency shifter processes");
        });
        assert_eq!(allocations, 0);
    }
}
