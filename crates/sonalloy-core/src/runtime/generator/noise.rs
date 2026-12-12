use crate::compiler::CompiledNoise;
use crate::definition::NoiseColor;
use crate::parameter::generator::NOISE_CORRELATION;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::modulation::ValueSpan;
use super::super::random::{bipolar_f32, splitmix64_finalizer};
use super::validate_generator_span;

const STREAM_SHARED: u64 = 0x7368_6172_6564_0001;
const STREAM_LEFT: u64 = 0x6c65_6674_0000_0002;
const STREAM_RIGHT: u64 = 0x7269_6768_7400_0003;
const PINK_ROWS: usize = 16;
const BROWN_ZERO_THRESHOLD: f32 = f32::EPSILON;

pub(crate) struct NoiseRuntime {
    color: NoiseColor,
    seed: u64,
    layer_hash: u64,
    brown_coefficient: f32,
    brown_gain: f32,
    shared: NoiseStream,
    left: NoiseStream,
    right: NoiseStream,
}

impl NoiseRuntime {
    pub(super) fn new(compiled: &CompiledNoise) -> Self {
        Self {
            color: compiled.color,
            seed: compiled.seed,
            layer_hash: compiled.layer_hash,
            brown_coefficient: compiled.brown_coefficient,
            brown_gain: compiled.brown_gain,
            shared: NoiseStream::new(1),
            left: NoiseStream::new(2),
            right: NoiseStream::new(3),
        }
    }

    pub(super) fn start(&mut self, note_id: u64) {
        self.shared.reset(stream_seed(
            self.seed,
            self.layer_hash,
            note_id,
            STREAM_SHARED,
        ));
        self.left.reset(stream_seed(
            self.seed,
            self.layer_hash,
            note_id,
            STREAM_LEFT,
        ));
        self.right.reset(stream_seed(
            self.seed,
            self.layer_hash,
            note_id,
            STREAM_RIGHT,
        ));
    }

    pub(super) fn render(
        &mut self,
        frames: usize,
        correlation: &ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        validate_correlation(correlation)?;
        for index in 0..frames {
            #[allow(clippy::cast_precision_loss)]
            let correlation = correlation.value_at(index, frames);
            let shared = self
                .shared
                .next(self.color, self.brown_coefficient, self.brown_gain);
            let independent_left =
                self.left
                    .next(self.color, self.brown_coefficient, self.brown_gain);
            let independent_right =
                self.right
                    .next(self.color, self.brown_coefficient, self.brown_gain);
            let shared_gain = correlation.sqrt();
            let independent_gain = (1.0 - correlation).sqrt();
            left[index] = shared.mul_add(shared_gain, independent_left * independent_gain);
            right[index] = shared.mul_add(shared_gain, independent_right * independent_gain);
        }
        if left[..frames]
            .iter()
            .chain(&right[..frames])
            .all(|sample| sample.is_finite())
        {
            Ok(())
        } else {
            Err(ProcessError::ProcessorFailure {
                kind: ProcessorFailureKind::NonFinite,
            })
        }
    }

    pub(super) fn reset(&mut self) {
        self.shared.reset(1);
        self.left.reset(2);
        self.right.reset(3);
    }
}

fn validate_correlation(correlation: &ValueSpan) -> Result<(), ProcessError> {
    validate_generator_span(correlation, NOISE_CORRELATION)
}

struct NoiseStream {
    random: Prng,
    pink_rows: [f32; PINK_ROWS],
    pink_sum: f32,
    pink_counter: u32,
    pink_gain: f32,
    brown_state: f32,
}

impl NoiseStream {
    fn new(seed: u64) -> Self {
        #[allow(clippy::cast_precision_loss)]
        let pink_gain = 1.0 / (PINK_ROWS as f32 + 1.0).sqrt();
        Self {
            random: Prng::new(seed),
            pink_rows: [0.0; PINK_ROWS],
            pink_sum: 0.0,
            pink_counter: 0,
            pink_gain,
            brown_state: 0.0,
        }
    }

    fn reset(&mut self, seed: u64) {
        self.random = Prng::new(seed);
        for row in &mut self.pink_rows {
            *row = self.random.next_bipolar();
        }
        self.pink_sum = self.pink_rows.iter().sum();
        self.pink_counter = 0;
        self.brown_state = 0.0;
    }

    fn next(&mut self, color: NoiseColor, brown_coefficient: f32, brown_gain: f32) -> f32 {
        let white = self.random.next_bipolar();
        match color {
            NoiseColor::White => white,
            NoiseColor::Pink => self.next_pink(white),
            NoiseColor::Brown => {
                let input_gain = 1.0 - brown_coefficient;
                self.brown_state = brown_coefficient.mul_add(self.brown_state, input_gain * white);
                if self.brown_state.abs() < BROWN_ZERO_THRESHOLD {
                    self.brown_state = 0.0;
                }
                self.brown_state * brown_gain
            }
        }
    }

    fn next_pink(&mut self, white: f32) -> f32 {
        self.pink_counter = self.pink_counter.wrapping_add(1);
        let row = usize::try_from(self.pink_counter.trailing_zeros())
            .unwrap_or(usize::MAX)
            .min(PINK_ROWS - 1);
        let replacement = self.random.next_bipolar();
        self.pink_sum += replacement - self.pink_rows[row];
        self.pink_rows[row] = replacement;
        (self.pink_sum + white) * self.pink_gain
    }
}

struct Prng {
    state: u64,
}

impl Prng {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    fn next_bipolar(&mut self) -> f32 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        bipolar_f32(splitmix64_finalizer(self.state))
    }
}

fn stream_seed(seed: u64, layer_hash: u64, note_id: u64, stream: u64) -> u64 {
    splitmix64_finalizer(seed ^ layer_hash ^ note_id ^ stream)
}

#[cfg(test)]
mod tests {
    use super::{NoiseRuntime, NoiseStream, STREAM_LEFT, STREAM_SHARED, stream_seed};
    use crate::compiler::CompiledNoise;
    use crate::definition::NoiseColor;
    use crate::parameter::ParameterHandle;
    use crate::runtime::dsp::level_to_db;
    use crate::runtime::modulation::ValueSpan;
    use crate::runtime::processor::test_support::rms;

    fn compiled_noise(color: NoiseColor, seed: u64) -> CompiledNoise {
        CompiledNoise {
            color,
            seed,
            correlation: ParameterHandle::new(0),
            layer_hash: 0x1234_5678_9abc_def0,
            brown_coefficient: 0.997,
            brown_gain: 25.0,
        }
    }

    #[test]
    fn colors_produce_finite_bounded_samples() {
        for color in [NoiseColor::White, NoiseColor::Pink, NoiseColor::Brown] {
            let mut stream = NoiseStream::new(42);
            let samples: Vec<_> = (0..4096).map(|_| stream.next(color, 0.997, 25.0)).collect();
            assert!(samples.iter().all(|sample| sample.is_finite()));
        }
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn every_color_matches_the_white_rms_at_supported_rates() {
        for sample_rate in [44_100.0_f64, 48_000.0, 96_000.0] {
            let alpha = (-std::f64::consts::TAU * 20.0 / sample_rate).exp() as f32;
            let brown_gain = ((1.0 + alpha) / (1.0 - alpha)).sqrt();
            for color in [NoiseColor::White, NoiseColor::Pink, NoiseColor::Brown] {
                let mut estimate = 0.0_f32;
                for seed in [9_u64, 10, 11, 12] {
                    let mut stream = NoiseStream::new(seed);
                    let samples: Vec<f32> = (0..200_000)
                        .map(|_| stream.next(color, alpha, brown_gain))
                        .collect();
                    estimate += rms(&samples[samples.len() / 2..]);
                }
                let steady = estimate / 4.0;
                assert!(
                    (steady - 0.577_35).abs() <= 0.03,
                    "{color:?} at {sample_rate}: rms {steady}"
                );
            }
        }
    }

    #[test]
    fn pink_warm_start_matches_the_steady_rms_immediately() {
        let mut window = Vec::new();
        let mut steady = Vec::new();
        for seed in 1..=32_u64 {
            let mut stream = NoiseStream::new(seed);
            stream.reset(seed);
            window.extend((0..64).map(|_| stream.next(NoiseColor::Pink, 0.997, 1.0)));
            steady.extend((0..4_096).map(|_| stream.next(NoiseColor::Pink, 0.997, 1.0)));
        }
        let window_rms = rms(&window);
        let steady_rms = rms(&steady[steady.len() / 2..]);
        let deviation_db = level_to_db(window_rms / steady_rms);
        assert!(
            deviation_db.abs() < 3.0,
            "warm start deviates {deviation_db} dB"
        );
    }

    #[test]
    fn seed_mixing_is_stable_and_note_specific() {
        let first = stream_seed(7, 11, 13, STREAM_SHARED);
        assert_eq!(first, stream_seed(7, 11, 13, STREAM_SHARED));
        assert_ne!(first, stream_seed(7, 11, 14, STREAM_SHARED));
        assert_ne!(first, stream_seed(7, 11, 13, STREAM_LEFT));
    }

    #[test]
    fn noise_seed_correlation_reset_and_partition_are_deterministic() {
        let correlated_span = ValueSpan::linear(1.0, 1.0);
        let mut correlated = NoiseRuntime::new(&compiled_noise(NoiseColor::White, 7));
        correlated.start(13);
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        correlated
            .render(512, &correlated_span, &mut left, &mut right)
            .expect("correlated noise renders");
        assert_eq!(left, right);

        let mut independent = NoiseRuntime::new(&compiled_noise(NoiseColor::White, 7));
        independent.start(13);
        let mut independent_left = vec![0.0; 512];
        let mut independent_right = vec![0.0; 512];
        independent
            .render(
                512,
                &ValueSpan::linear(0.0, 0.0),
                &mut independent_left,
                &mut independent_right,
            )
            .expect("independent noise renders");
        assert!(
            independent_left
                .iter()
                .zip(&independent_right)
                .any(|(left, right)| left.to_bits() != right.to_bits())
        );

        correlated.reset();
        correlated.start(13);
        let mut repeated_left = vec![0.0; 512];
        let mut repeated_right = vec![0.0; 512];
        correlated
            .render(
                512,
                &correlated_span,
                &mut repeated_left,
                &mut repeated_right,
            )
            .expect("reset noise renders");
        assert_eq!(left, repeated_left);
        assert_eq!(right, repeated_right);

        let compiled = compiled_noise(NoiseColor::Pink, 99);
        let span = ValueSpan::linear(0.4, 0.4);
        let mut one_block = NoiseRuntime::new(&compiled);
        one_block.start(5);
        let mut whole_left = vec![0.0; 257];
        let mut whole_right = vec![0.0; 257];
        one_block
            .render(257, &span, &mut whole_left, &mut whole_right)
            .expect("whole block renders");

        let mut split = NoiseRuntime::new(&compiled);
        split.start(5);
        let mut split_left = vec![0.0; 257];
        let mut split_right = vec![0.0; 257];
        let mut offset = 0;
        for length in [32, 64, 161] {
            split
                .render(
                    length,
                    &span,
                    &mut split_left[offset..offset + length],
                    &mut split_right[offset..offset + length],
                )
                .expect("split block renders");
            offset += length;
        }
        assert_eq!(whole_left, split_left);
        assert_eq!(whole_right, split_right);
    }
}
