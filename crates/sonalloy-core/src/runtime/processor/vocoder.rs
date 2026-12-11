use crate::compiler::{CompiledVocoderProcessor, VOCODER_BANDS};
use crate::process::{ProcessError, ProcessSpec, ProcessorFailureKind};
use crate::runtime::external_audio::{ExternalAudioBlock, ExternalInputDelay};

use super::ValueSpan;
use super::biquad::{BiquadCoefficients, BiquadState, flush_denormal};

#[allow(clippy::excessive_precision)]
const CASCADE_BANDWIDTH_CORRECTION: f32 = 1.553_773_97;
const UNVOICED_HIGH_PASS_HZ: f32 = 5_500.0;
const UNVOICED_ENVELOPE_HZ: f32 = 80.0;
const UNVOICED_GAIN: f32 = 1.4;
const NOISE_SEED_LEFT: u32 = 0x9E37_79B9;
const NOISE_SEED_RIGHT: u32 = 0x85EB_CA6B;

pub(crate) struct VocoderRuntime {
    coefficients: [BiquadCoefficients; VOCODER_BANDS],
    envelope_coefficients: [BiquadCoefficients; VOCODER_BANDS],
    carrier_left: [[BiquadState; 2]; VOCODER_BANDS],
    carrier_right: [[BiquadState; 2]; VOCODER_BANDS],
    modulator_left: [[BiquadState; 2]; VOCODER_BANDS],
    modulator_right: [[BiquadState; 2]; VOCODER_BANDS],
    envelope_low_pass_left: [BiquadState; VOCODER_BANDS],
    envelope_low_pass_right: [BiquadState; VOCODER_BANDS],
    envelopes_left: [f32; VOCODER_BANDS],
    envelopes_right: [f32; VOCODER_BANDS],
    attack_coeff: f32,
    release_coeff: f32,
    unvoiced_mix: f32,
    unvoiced_high_pass: BiquadCoefficients,
    unvoiced_envelope_low_pass: BiquadCoefficients,
    unvoiced_modulator_left: BiquadState,
    unvoiced_modulator_right: BiquadState,
    unvoiced_noise_left: BiquadState,
    unvoiced_noise_right: BiquadState,
    unvoiced_envelope_left: BiquadState,
    unvoiced_envelope_right: BiquadState,
    unvoiced_energy_left: f32,
    unvoiced_energy_right: f32,
    noise_left: u32,
    noise_right: u32,
    external_input: ExternalInputDelay,
}

impl VocoderRuntime {
    pub(crate) fn new(
        compiled: &CompiledVocoderProcessor,
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        #[allow(clippy::cast_possible_truncation)]
        let sample_rate = spec.sample_rate as f32;
        let maximum = 12_000.0_f32.min(sample_rate * 0.45).max(80.0);
        let minimum = 80.0_f32.min(maximum / 2.0_f32.powf(23.0 / 6.0));
        let ratio = (maximum / minimum).powf(1.0 / 23.0);
        let mut coefficients = [BiquadCoefficients {
            b0: 0.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }; VOCODER_BANDS];
        let mut envelope_coefficients = coefficients;
        for (index, coefficient) in coefficients.iter_mut().enumerate() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            let frequency = minimum * ratio.powi(index as i32);
            let edge_ratio = ratio.sqrt();
            let target_bandwidth = (frequency * edge_ratio - frequency / edge_ratio).max(10.0);
            *coefficient = BiquadCoefficients::band_pass(
                sample_rate,
                frequency,
                target_bandwidth * CASCADE_BANDWIDTH_CORRECTION,
            )?;
            envelope_coefficients[index] =
                BiquadCoefficients::low_pass(sample_rate, (0.25 * frequency).min(50.0), 0.5)?;
        }
        Ok(Self {
            coefficients,
            envelope_coefficients,
            carrier_left: [[BiquadState::default(); 2]; VOCODER_BANDS],
            carrier_right: [[BiquadState::default(); 2]; VOCODER_BANDS],
            modulator_left: [[BiquadState::default(); 2]; VOCODER_BANDS],
            modulator_right: [[BiquadState::default(); 2]; VOCODER_BANDS],
            envelope_low_pass_left: [BiquadState::default(); VOCODER_BANDS],
            envelope_low_pass_right: [BiquadState::default(); VOCODER_BANDS],
            envelopes_left: [0.0; VOCODER_BANDS],
            envelopes_right: [0.0; VOCODER_BANDS],
            attack_coeff: compiled.attack_coeff,
            release_coeff: compiled.release_coeff,
            unvoiced_mix: compiled.unvoiced_mix,
            unvoiced_high_pass: BiquadCoefficients::high_pass(
                sample_rate,
                UNVOICED_HIGH_PASS_HZ,
                std::f32::consts::FRAC_1_SQRT_2,
            )?,
            unvoiced_envelope_low_pass: BiquadCoefficients::low_pass(
                sample_rate,
                UNVOICED_ENVELOPE_HZ,
                0.5,
            )?,
            unvoiced_modulator_left: BiquadState::default(),
            unvoiced_modulator_right: BiquadState::default(),
            unvoiced_noise_left: BiquadState::default(),
            unvoiced_noise_right: BiquadState::default(),
            unvoiced_envelope_left: BiquadState::default(),
            unvoiced_envelope_right: BiquadState::default(),
            unvoiced_energy_left: 0.0,
            unvoiced_energy_right: 0.0,
            noise_left: NOISE_SEED_LEFT,
            noise_right: NOISE_SEED_RIGHT,
            external_input: ExternalInputDelay::new(compiled.external_input_alignment_frames),
        })
    }

    pub(crate) fn process(
        &mut self,
        modulator_gain_db: ValueSpan,
        output_gain_db: ValueSpan,
        mix: ValueSpan,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let modulator_gain = db_to_linear(modulator_gain_db.value_at(index, left.len()));
            let output_gain = db_to_linear(output_gain_db.value_at(index, left.len()));
            let mix_value = mix.value_at(index, left.len()).clamp(0.0, 1.0);
            if !modulator_gain.is_finite()
                || !output_gain.is_finite()
                || !mix_value.is_finite()
                || !left[index].is_finite()
                || !right[index].is_finite()
            {
                return Err(non_finite());
            }
            let (external_left, external_right) = self.external_input.next(external, index);
            let modulator_left = external_left * modulator_gain;
            let modulator_right = external_right * modulator_gain;
            let mut wet_left = 0.0;
            let mut wet_right = 0.0;
            for band in 0..VOCODER_BANDS {
                let mut modulator_band_left = modulator_left;
                let mut modulator_band_right = modulator_right;
                let mut carrier_band_left = left[index];
                let mut carrier_band_right = right[index];
                for stage in 0..2 {
                    modulator_band_left = self.modulator_left[band][stage]
                        .process(self.coefficients[band], modulator_band_left)?;
                    modulator_band_right = self.modulator_right[band][stage]
                        .process(self.coefficients[band], modulator_band_right)?;
                    carrier_band_left = self.carrier_left[band][stage]
                        .process(self.coefficients[band], carrier_band_left)?;
                    carrier_band_right = self.carrier_right[band][stage]
                        .process(self.coefficients[band], carrier_band_right)?;
                }
                let envelope_left = detect_envelope(
                    modulator_band_left,
                    &mut self.envelopes_left[band],
                    &mut self.envelope_low_pass_left[band],
                    self.envelope_coefficients[band],
                    self.attack_coeff,
                    self.release_coeff,
                )?;
                let envelope_right = detect_envelope(
                    modulator_band_right,
                    &mut self.envelopes_right[band],
                    &mut self.envelope_low_pass_right[band],
                    self.envelope_coefficients[band],
                    self.attack_coeff,
                    self.release_coeff,
                )?;
                let polarity = if band % 2 == 0 { 1.0_f32 } else { -1.0_f32 };
                wet_left += polarity * carrier_band_left * envelope_left;
                wet_right += polarity * carrier_band_right * envelope_right;
            }

            let unvoiced_left = detect_unvoiced(
                modulator_left,
                &mut self.unvoiced_modulator_left,
                self.unvoiced_high_pass,
                &mut self.unvoiced_energy_left,
                &mut self.unvoiced_envelope_left,
                self.unvoiced_envelope_low_pass,
                self.attack_coeff,
                self.release_coeff,
            )?;
            let unvoiced_right = detect_unvoiced(
                modulator_right,
                &mut self.unvoiced_modulator_right,
                self.unvoiced_high_pass,
                &mut self.unvoiced_energy_right,
                &mut self.unvoiced_envelope_right,
                self.unvoiced_envelope_low_pass,
                self.attack_coeff,
                self.release_coeff,
            )?;
            let noise_left = next_noise(&mut self.noise_left);
            let noise_right = next_noise(&mut self.noise_right);
            let filtered_noise_left = self
                .unvoiced_noise_left
                .process(self.unvoiced_high_pass, noise_left)?;
            let filtered_noise_right = self
                .unvoiced_noise_right
                .process(self.unvoiced_high_pass, noise_right)?;
            wet_left += filtered_noise_left * unvoiced_left * self.unvoiced_mix * UNVOICED_GAIN;
            wet_right += filtered_noise_right * unvoiced_right * self.unvoiced_mix * UNVOICED_GAIN;

            wet_left *= output_gain;
            wet_right *= output_gain;
            left[index] = left[index] * (1.0 - mix_value) + wet_left * mix_value;
            right[index] = right[index] * (1.0 - mix_value) + wet_right * mix_value;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        for band in 0..VOCODER_BANDS {
            for stage in 0..2 {
                self.carrier_left[band][stage].reset();
                self.carrier_right[band][stage].reset();
                self.modulator_left[band][stage].reset();
                self.modulator_right[band][stage].reset();
            }
            self.envelope_low_pass_left[band].reset();
            self.envelope_low_pass_right[band].reset();
        }
        self.envelopes_left.fill(0.0);
        self.envelopes_right.fill(0.0);
        self.unvoiced_modulator_left.reset();
        self.unvoiced_modulator_right.reset();
        self.unvoiced_noise_left.reset();
        self.unvoiced_noise_right.reset();
        self.unvoiced_envelope_left.reset();
        self.unvoiced_envelope_right.reset();
        self.unvoiced_energy_left = 0.0;
        self.unvoiced_energy_right = 0.0;
        self.noise_left = NOISE_SEED_LEFT;
        self.noise_right = NOISE_SEED_RIGHT;
        self.external_input.reset();
    }
}

fn detect_envelope(
    input: f32,
    energy: &mut f32,
    low_pass: &mut BiquadState,
    coefficients: BiquadCoefficients,
    attack_coeff: f32,
    release_coeff: f32,
) -> Result<f32, ProcessError> {
    let square = input * input;
    let coefficient = if square > *energy {
        attack_coeff
    } else {
        release_coeff
    };
    *energy = flush_denormal(square + coefficient * (*energy - square));
    let rms = energy.sqrt();
    Ok(low_pass.process(coefficients, rms)?.max(0.0))
}

#[allow(clippy::too_many_arguments)]
fn detect_unvoiced(
    input: f32,
    high_pass: &mut BiquadState,
    high_pass_coefficients: BiquadCoefficients,
    energy: &mut f32,
    envelope: &mut BiquadState,
    envelope_coefficients: BiquadCoefficients,
    attack_coeff: f32,
    release_coeff: f32,
) -> Result<f32, ProcessError> {
    let filtered = high_pass.process(high_pass_coefficients, input)?;
    let square = filtered * filtered;
    let coefficient = if square > *energy {
        attack_coeff
    } else {
        release_coeff
    };
    *energy = flush_denormal(square + coefficient * (*energy - square));
    let rms = energy.sqrt();
    Ok(envelope.process(envelope_coefficients, rms)?.max(0.0))
}

fn next_noise(state: &mut u32) -> f32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    #[allow(clippy::cast_precision_loss)]
    {
        *state as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

fn db_to_linear(value: f32) -> f32 {
    10.0_f32.powf(value / 20.0)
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
    use super::VocoderRuntime;
    use crate::compiler::{CompiledVocoderParameters, CompiledVocoderProcessor};
    use crate::parameter::ParameterHandle;
    use crate::process::ProcessSpec;
    use crate::runtime::external_audio::ExternalAudioBlock;
    use crate::runtime::modulation::ValueSpan;

    fn compiled(unvoiced_mix: f32) -> CompiledVocoderProcessor {
        CompiledVocoderProcessor {
            attack_coeff: (-1.0_f32 / (0.008 * 48_000.0)).exp(),
            release_coeff: (-1.0_f32 / (0.080 * 48_000.0)).exp(),
            unvoiced_mix,
            parameters: CompiledVocoderParameters {
                modulator_gain_db: ParameterHandle::new(0),
                output_gain_db: ParameterHandle::new(1),
                mix: ParameterHandle::new(2),
            },
            external_input_alignment_frames: 0,
        }
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn sine(frequency: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                phase.sin()
            })
            .collect()
    }

    fn render(
        runtime: &mut VocoderRuntime,
        carrier_left: &mut [f32],
        carrier_right: &mut [f32],
        modulator_left: &[f32],
        modulator_right: &[f32],
    ) {
        runtime
            .process(
                span(0.0),
                span(0.0),
                span(1.0),
                ExternalAudioBlock::new(&[modulator_left, modulator_right]),
                carrier_left,
                carrier_right,
            )
            .expect("vocoder processes");
    }

    #[test]
    fn sibilance_raises_high_frequency_energy_when_unvoiced_mix_is_enabled() {
        let mut levels = Vec::new();
        for unvoiced_mix in [0.0_f32, 0.5] {
            let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
            let mut runtime =
                VocoderRuntime::new(&compiled(unvoiced_mix), spec).expect("vocoder prepares");
            let mut left = sine(1_000.0, 16_384);
            let mut right = left.clone();
            let modulator = sine(8_000.0, 16_384);
            render(&mut runtime, &mut left, &mut right, &modulator, &modulator);
            let difference_energy = left[8_192..]
                .windows(2)
                .map(|window| (window[1] - window[0]).powi(2))
                .sum::<f32>();
            levels.push(difference_energy);
        }
        assert!(levels[1] > levels[0] * 1.1, "levels {levels:?}");
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        let modulator = sine(8_000.0, 4_096);
        let mut whole = VocoderRuntime::new(&compiled(0.25), spec).expect("vocoder prepares");
        let mut whole_left = sine(440.0, 4_096);
        let mut whole_right = sine(660.0, 4_096);
        render(
            &mut whole,
            &mut whole_left,
            &mut whole_right,
            &modulator,
            &modulator,
        );

        for chunk in [1, 17, 32, 256] {
            let mut split = VocoderRuntime::new(&compiled(0.25), spec).expect("vocoder prepares");
            let mut split_left = sine(440.0, 4_096);
            let mut split_right = sine(660.0, 4_096);
            for (index, (left, right)) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
                .enumerate()
            {
                let start = index * chunk;
                let end = start + left.len();
                render(
                    &mut split,
                    left,
                    right,
                    &modulator[start..end],
                    &modulator[start..end],
                );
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
        let mut reset_left = sine(440.0, 4_096);
        let mut reset_right = sine(660.0, 4_096);
        render(
            &mut whole,
            &mut reset_left,
            &mut reset_right,
            &modulator,
            &modulator,
        );
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        let mut runtime = VocoderRuntime::new(&compiled(0.25), spec).expect("vocoder prepares");
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        let modulator = vec![0.25; 512];
        render(&mut runtime, &mut left, &mut right, &modulator, &modulator);
        let allocations = crate::test_allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, &modulator, &modulator);
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn band_envelopes_select_the_nearest_band() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        let mut runtime = VocoderRuntime::new(&compiled(0.0), spec).expect("vocoder prepares");
        #[allow(clippy::cast_precision_loss)]
        let ratio = (12_000.0_f32 / 80.0).powf(1.0 / 23.0);
        let target = 12_usize;
        let frequency = 80.0 * ratio.powi(12);
        let modulator: Vec<f32> = (0..48_000)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                phase.sin()
            })
            .collect();
        let mut left = vec![0.0; 48_000];
        let mut right = vec![0.0; 48_000];
        runtime
            .process(
                ValueSpan::linear(0.0, 0.0),
                ValueSpan::linear(0.0, 0.0),
                ValueSpan::linear(1.0, 1.0),
                ExternalAudioBlock::new(&[&modulator, &modulator]),
                &mut left,
                &mut right,
            )
            .expect("vocoder processes");
        let maximum = runtime
            .envelopes_left
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| left.total_cmp(right))
            .map(|(index, _)| index)
            .expect("vocoder has bands");
        assert_eq!(maximum, target);
        assert!(
            runtime.envelopes_left[target] > runtime.envelopes_left[target - 1] * 1.5
                && runtime.envelopes_left[target] > runtime.envelopes_left[target + 1] * 1.5
        );
    }
}
