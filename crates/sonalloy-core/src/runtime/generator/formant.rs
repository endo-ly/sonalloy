use crate::compiler::{CompiledFormant, CompiledFormantBand, CompiledFormantProfile};
use crate::definition::{MAX_PARTIALS, PhaseMode};
use crate::parameter::generator::{
    FORMANT_ASPIRATION, FORMANT_SHIFT, FORMANT_SPECTRAL_TILT, FORMANT_THROAT,
    FORMANT_VOWEL_POSITION,
};
use crate::process::{NoteId, ProcessError, ProcessSpec};
use crate::runtime::dsp::db_to_linear;
use crate::runtime::formant::{geometric_lerp, profile_pair};

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::super::modulation::{LayerGeneratorTargetSpan, ValueSpan};
use super::super::random::{bipolar_f32, splitmix64_finalizer};
use super::partial_bank::{PartialBankRuntime, alias_fade};
use super::{
    base_frequencies, deterministic_phase, ensure_finite, invalid_state, validate_generator_span,
};

const FORMANT_COUNT: usize = 5;
const SCHROEDER_REFERENCE_PARTIALS: f64 = 64.0;
const ASPIRATION_CENTER_HZ: f32 = 2_200.0;
const ASPIRATION_Q: f32 = 1.2;
const ASPIRATION_LEVEL: f32 = 0.18;
const STREAM_ASPIRATION: u64 = 0x666f_726d_616e_7401;

pub(crate) struct FormantRuntime {
    bank: PartialBankRuntime,
    profiles: Box<[CompiledFormantProfile]>,
    target_gains: [f32; MAX_PARTIALS],
    target_ratios: [f32; MAX_PARTIALS],
    partial_count: usize,
    phase_mode: PhaseMode,
    aspiration_filter: SvfFilter,
    aspiration_coefficients: SvfCoefficients,
    random_state: u64,
    layer_hash: u64,
}

impl FormantRuntime {
    pub(super) fn new(compiled: &CompiledFormant, spec: ProcessSpec) -> Result<Self, ProcessError> {
        let partial_count = compiled.partial_count;
        if !(1..=MAX_PARTIALS).contains(&partial_count)
            || !(1..=8).contains(&compiled.profiles.len())
            || compiled
                .profiles
                .iter()
                .any(|profile| profile.formants.len() != FORMANT_COUNT)
        {
            return Err(invalid_state());
        }
        let bank = PartialBankRuntime::new(
            schroeder_phases(),
            partial_count,
            spec.sample_rate,
            std::sync::Arc::clone(&compiled.sine_table),
        )?;
        #[allow(clippy::cast_precision_loss)]
        let target_ratios = std::array::from_fn(|index| (index + 1) as f32);
        Ok(Self {
            bank,
            profiles: compiled.profiles.clone(),
            target_gains: [0.0; MAX_PARTIALS],
            target_ratios,
            partial_count,
            phase_mode: compiled.phase_mode,
            aspiration_filter: SvfFilter::default(),
            aspiration_coefficients: SvfCoefficients::compute(
                spec.sample_rate,
                SvfMode::BandPass,
                ASPIRATION_CENTER_HZ,
                ASPIRATION_Q,
                0.0,
            ),
            random_state: 0,
            layer_hash: compiled.layer_hash,
        })
    }

    pub(super) fn start(&mut self, note_id: NoteId, layer_index: usize) {
        self.random_state = splitmix64_finalizer(self.layer_hash ^ note_id ^ STREAM_ASPIRATION);
        self.aspiration_filter.reset();
        match self.phase_mode {
            PhaseMode::Reset => self.bank.start(true),
            PhaseMode::FreeRun => self.bank.start(false),
            PhaseMode::RandomDeterministic => {
                let mut phases = [0.0; MAX_PARTIALS];
                for (index, phase) in phases[..self.partial_count].iter_mut().enumerate() {
                    *phase = deterministic_phase(note_id, layer_index, index);
                }
                self.bank.set_phases(&phases);
                self.bank.start(false);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        &mut self,
        frames: usize,
        note_number: u8,
        tuning_start: f32,
        tuning_end: f32,
        sample_rate: f64,
        targets: &LayerGeneratorTargetSpan,
        mono: &mut [f32],
    ) -> Result<(), ProcessError> {
        if frames == 0 {
            return Ok(());
        }
        let LayerGeneratorTargetSpan::Formant {
            vowel_position,
            formant_shift,
            throat,
            spectral_tilt,
            aspiration,
        } = targets
        else {
            return Err(invalid_state());
        };
        if mono.len() < frames || !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(invalid_state());
        }
        validate_generator_span(vowel_position, FORMANT_VOWEL_POSITION)?;
        validate_generator_span(formant_shift, FORMANT_SHIFT)?;
        validate_generator_span(throat, FORMANT_THROAT)?;
        validate_generator_span(spectral_tilt, FORMANT_SPECTRAL_TILT)?;
        validate_generator_span(aspiration, FORMANT_ASPIRATION)?;
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        let base_frequency = ValueSpan::linear(base_start, base_end);
        for (frame, sample) in mono.iter_mut().take(frames).enumerate() {
            let current_frequency = base_frequency.value_at(frame, frames);
            if self.bank.controls_due() {
                self.update_spectral_controls(
                    current_frequency,
                    vowel_position.value_at(frame, frames),
                    formant_shift.value_at(frame, frames),
                    throat.value_at(frame, frames),
                    spectral_tilt.value_at(frame, frames),
                    sample_rate,
                )?;
            }
            let harmonics = self.bank.render_sample(current_frequency, |_| 1.0)?;
            self.random_state = self.random_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let white = bipolar_f32(splitmix64_finalizer(self.random_state));
            let breath = self
                .aspiration_filter
                .process_with_coeffs(white, &self.aspiration_coefficients);
            *sample = breath.mul_add(
                aspiration.value_at(frame, frames) * ASPIRATION_LEVEL,
                harmonics,
            );
            self.bank.advance_control_frame();
        }
        ensure_finite(&mono[..frames])
    }

    pub(super) fn reset(&mut self) {
        self.bank.reset();
        self.aspiration_filter.reset();
        self.random_state = 0;
    }

    fn update_spectral_controls(
        &mut self,
        base_frequency: f32,
        vowel_position: f32,
        formant_shift: f32,
        throat: f32,
        spectral_tilt: f32,
        sample_rate: f64,
    ) -> Result<(), ProcessError> {
        if !base_frequency.is_finite()
            || base_frequency <= 0.0
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
        {
            return Err(ProcessError::InvalidFrequency);
        }
        let (first, second, profile_mix) = profile_pair(&self.profiles, vowel_position)?;
        let shift_ratio = 2.0_f32.powf(formant_shift / 1200.0);
        let bandwidth_multiplier = 2.0_f32.powf(2.0 * (throat - 0.5));
        if !shift_ratio.is_finite() || shift_ratio <= 0.0 || !bandwidth_multiplier.is_finite() {
            return Err(super::non_finite());
        }
        let mut bands = [CompiledFormantBand {
            frequency_hz: 0.0,
            bandwidth_hz: 0.0,
            gain_db: 0.0,
        }; FORMANT_COUNT];
        for (index, band) in bands.iter_mut().enumerate() {
            let first_band = first.formants[index];
            let second_band = second.formants[index];
            band.frequency_hz = geometric_lerp(
                first_band.frequency_hz,
                second_band.frequency_hz,
                profile_mix,
            ) * shift_ratio;
            band.bandwidth_hz = geometric_lerp(
                first_band.bandwidth_hz,
                second_band.bandwidth_hz,
                profile_mix,
            ) * shift_ratio
                * bandwidth_multiplier;
            band.gain_db =
                first_band.gain_db + (second_band.gain_db - first_band.gain_db) * profile_mix;
            if !band.frequency_hz.is_finite()
                || !band.bandwidth_hz.is_finite()
                || band.frequency_hz <= 0.0
                || band.bandwidth_hz <= 0.0
            {
                return Err(ProcessError::InvalidFrequency);
            }
        }
        let mut raw_energy = 0.0_f32;
        for index in 0..self.partial_count {
            let ratio = self.target_ratios[index];
            let frequency = f64::from(base_frequency) * f64::from(ratio);
            if !frequency.is_finite() || frequency <= 0.0 {
                return Err(ProcessError::InvalidFrequency);
            }
            #[allow(clippy::cast_possible_truncation)]
            let frequency_hz = frequency as f32;
            let raw = cascade_envelope(&bands, frequency_hz);
            if !raw.is_finite() {
                return Err(super::non_finite());
            }
            self.target_gains[index] = raw;
            raw_energy += raw * raw;
        }
        if !raw_energy.is_finite() {
            return Err(super::non_finite());
        }
        let normalization = 1.0 / raw_energy.sqrt().max(1.0e-6);
        for index in 0..self.partial_count {
            let ratio = self.target_ratios[index];
            let frequency = f64::from(base_frequency) * f64::from(ratio);
            let tilt = db_to_linear(spectral_tilt * ratio.log2());
            let fade = alias_fade(frequency, sample_rate);
            let gain = self.target_gains[index] * normalization * tilt * fade;
            if !gain.is_finite() {
                return Err(super::non_finite());
            }
            self.target_gains[index] = gain;
        }
        self.bank
            .update_targets(&self.target_gains, &self.target_ratios)
    }
}

/// Cascade all-pole vocal-tract envelope with band-local gain weighting.
fn cascade_envelope(bands: &[CompiledFormantBand], frequency_hz: f32) -> f32 {
    let mut cascade = 1.0_f32;
    let mut weighted_gain = 0.0_f32;
    let mut weight_sum = 0.0_f32;
    let frequency_squared = frequency_hz * frequency_hz;
    for band in bands {
        let center_squared = band.frequency_hz * band.frequency_hz;
        let difference = center_squared - frequency_squared;
        let bandwidth_term = band.bandwidth_hz * frequency_hz;
        let denominator = (difference * difference + bandwidth_term * bandwidth_term).max(1.0e-6);
        cascade *= center_squared / denominator.sqrt();
        let weight = bandwidth_term * bandwidth_term / denominator;
        weighted_gain += db_to_linear(band.gain_db) * weight;
        weight_sum += weight;
    }
    cascade * (weighted_gain / (weight_sum + 1.0e-12))
}

/// Deterministic Schroeder phases that spread partial onsets across the cycle.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn schroeder_phases() -> [f32; MAX_PARTIALS] {
    std::array::from_fn(|index| {
        let order = (index + 1) as f64;
        (-(order * (order - 1.0) / (2.0 * SCHROEDER_REFERENCE_PARTIALS))).rem_euclid(1.0) as f32
    })
}

#[cfg(test)]
mod tests {
    use super::{
        FORMANT_COUNT, FormantRuntime, alias_fade, cascade_envelope, geometric_lerp, profile_pair,
        schroeder_phases,
    };
    use crate::compiler::{
        CompiledFormant, CompiledFormantBand, CompiledFormantParameters, CompiledFormantProfile,
    };
    use crate::definition::PhaseMode;
    use crate::parameter::ParameterHandle;
    use crate::process::ProcessSpec;
    use crate::runtime::dsp::db_to_linear;

    #[test]
    fn profile_position_uses_adjacent_profiles_and_clamps_only_the_final_segment() {
        let band = |frequency_hz| CompiledFormantBand {
            frequency_hz,
            bandwidth_hz: frequency_hz / 10.0,
            gain_db: 0.0,
        };
        let profiles = vec![
            CompiledFormantProfile {
                id: "a".to_owned(),
                formants: [band(100.0); FORMANT_COUNT],
            },
            CompiledFormantProfile {
                id: "i".to_owned(),
                formants: [band(1_000.0); FORMANT_COUNT],
            },
            CompiledFormantProfile {
                id: "u".to_owned(),
                formants: [band(10_000.0); FORMANT_COUNT],
            },
        ];
        let (first, second, mix) = profile_pair(&profiles, 0.25).expect("position is valid");
        assert_eq!(first.id, "a");
        assert_eq!(second.id, "i");
        assert!((mix - 0.5).abs() < 1.0e-6);

        let (first, second, mix) = profile_pair(&profiles, 1.0).expect("position is valid");
        assert_eq!(first.id, "i");
        assert_eq!(second.id, "u");
        assert!((mix - 1.0).abs() < 1.0e-6);
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn alias_fade_attenuates_high_partials_after_normalization() {
        const TABLE_LENGTH: usize = 4_096;
        let sine_table = std::sync::Arc::from(
            (0..=TABLE_LENGTH)
                .map(|index| (std::f32::consts::TAU * index as f32 / TABLE_LENGTH as f32).sin())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let band = CompiledFormantBand {
            frequency_hz: 700.0,
            bandwidth_hz: 130.0,
            gain_db: 0.0,
        };
        let compiled = CompiledFormant {
            partial_count: 8,
            phase_mode: PhaseMode::Reset,
            profiles: vec![CompiledFormantProfile {
                id: "test".to_owned(),
                formants: [band; FORMANT_COUNT],
            }]
            .into_boxed_slice(),
            parameters: CompiledFormantParameters {
                vowel_position: ParameterHandle::new(0),
                formant_shift: ParameterHandle::new(1),
                throat: ParameterHandle::new(2),
                spectral_tilt: ParameterHandle::new(3),
                aspiration: ParameterHandle::new(4),
            },
            sine_table,
            layer_hash: 1,
        };
        let spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("spec");
        let mut runtime = FormantRuntime::new(&compiled, spec).expect("runtime");
        runtime
            .update_spectral_controls(20_000.0, 0.0, 0.0, 0.5, 0.0, 48_000.0)
            .expect("controls update");
        let fade = alias_fade(20_000.0, 48_000.0);
        assert!(fade > 0.0 && fade < 1.0);
        assert!(
            runtime.target_gains[0] < 0.5,
            "normalization restored the alias-faded partial: {}",
            runtime.target_gains[0]
        );
        assert_eq!(runtime.target_gains[1], 0.0);
    }

    #[test]
    fn profile_interpolation_uses_log_frequency_and_linear_gain() {
        assert!((geometric_lerp(100.0, 400.0, 0.5) - 200.0).abs() < 1.0e-4);
        assert!(db_to_linear(-6.0).is_finite());
    }

    #[test]
    fn unity_gain_bands_form_the_all_pole_cascade() {
        let bands = [
            CompiledFormantBand {
                frequency_hz: 700.0,
                bandwidth_hz: 130.0,
                gain_db: 0.0,
            },
            CompiledFormantBand {
                frequency_hz: 1_220.0,
                bandwidth_hz: 170.0,
                gain_db: 0.0,
            },
            CompiledFormantBand {
                frequency_hz: 2_600.0,
                bandwidth_hz: 220.0,
                gain_db: 0.0,
            },
            CompiledFormantBand {
                frequency_hz: 3_300.0,
                bandwidth_hz: 250.0,
                gain_db: 0.0,
            },
            CompiledFormantBand {
                frequency_hz: 4_200.0,
                bandwidth_hz: 300.0,
                gain_db: 0.0,
            },
        ];
        let mut expected = 1.0_f32;
        for band in bands {
            let difference = band.frequency_hz * band.frequency_hz - 1_000.0 * 1_000.0;
            let bandwidth_term = band.bandwidth_hz * 1_000.0;
            expected *= band.frequency_hz * band.frequency_hz
                / (difference * difference + bandwidth_term * bandwidth_term).sqrt();
        }
        let actual = cascade_envelope(&bands, 1_000.0);
        assert!((actual / expected - 1.0).abs() < 1.0e-5);
    }

    #[test]
    fn schroeder_phases_are_normalized_and_monotonic_offsets() {
        let phases = schroeder_phases();
        assert!(phases.iter().all(|phase| (0.0..1.0).contains(phase)));
        assert_ne!(phases[0].to_bits(), phases[1].to_bits());
    }
}
