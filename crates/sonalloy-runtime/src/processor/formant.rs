use crate::dsp::db_to_linear;
use crate::formant::{geometric_lerp, profile_pair};
use crate::ir::CompiledFormantProfile;
use crate::process::ProcessError;
use sonalloy_schema::definition::FormantTopologyDefinition;

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::ValueSpan;

const FORMANT_BANDS: usize = 5;
const PARALLEL_POLARITY: [f32; FORMANT_BANDS] = [1.0, -1.0, 1.0, -1.0, 1.0];
const CASCADE_GAIN: f32 = 12.0;

pub(crate) struct FormantProcessorRuntime {
    sample_rate: f32,
    profiles: Box<[CompiledFormantProfile]>,
    topology: FormantTopologyDefinition,
    left: [SvfFilter; FORMANT_BANDS],
    right: [SvfFilter; FORMANT_BANDS],
    cached_settings: Option<CachedSettings>,
}

#[derive(Clone, Copy)]
struct Settings {
    coefficients: [SvfCoefficients; FORMANT_BANDS],
    gains: [f32; FORMANT_BANDS],
    output_gain: f32,
}

#[derive(Clone, Copy)]
struct CachedSettings {
    position_bits: u32,
    shift_cents_bits: u32,
    throat_bits: u32,
    settings: Settings,
}

struct VaryingParams {
    vowel_position: ValueSpan,
    formant_shift: ValueSpan,
    throat: ValueSpan,
    frames: usize,
    constant_shift: Option<f32>,
    constant_bandwidth_scale: Option<f32>,
}

impl VaryingParams {
    fn new(
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
        frames: usize,
    ) -> Self {
        Self {
            vowel_position,
            formant_shift,
            throat,
            frames,
            constant_shift: formant_shift
                .is_constant()
                .then(|| crate::ir::cents_to_ratio(formant_shift.start)),
            constant_bandwidth_scale: throat
                .is_constant()
                .then(|| 2.0_f32.powf(2.0 * (throat.start - 0.5))),
        }
    }

    fn resolve(
        &self,
        runtime: &mut FormantProcessorRuntime,
        index: usize,
    ) -> Result<Settings, ProcessError> {
        let position = span_value_at(self.vowel_position, index, self.frames);
        let shift_cents = span_value_at(self.formant_shift, index, self.frames);
        let throat_value = span_value_at(self.throat, index, self.frames);
        runtime.resolve_settings(
            position,
            shift_cents,
            throat_value,
            self.constant_shift,
            self.constant_bandwidth_scale,
        )
    }
}

#[inline]
fn span_value_at(span: ValueSpan, index: usize, frames: usize) -> f32 {
    if span.is_constant() {
        span.start
    } else {
        span.value_at(index, frames)
    }
}

impl FormantProcessorRuntime {
    pub(crate) fn new(
        profiles: &[CompiledFormantProfile],
        sample_rate: f32,
        topology: FormantTopologyDefinition,
    ) -> Result<Self, ProcessError> {
        if profiles.is_empty() || profiles.len() > 8 {
            return Err(ProcessError::invalid_state());
        }
        Ok(Self {
            sample_rate,
            profiles: profiles.to_vec().into_boxed_slice(),
            topology,
            left: [SvfFilter::default(); FORMANT_BANDS],
            right: [SvfFilter::default(); FORMANT_BANDS],
            cached_settings: None,
        })
    }

    pub(crate) fn process_mono(
        &mut self,
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
        mix: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let frames = buffer.len();
        let constant = self.constant_settings(vowel_position, formant_shift, throat)?;
        if frames == 0 {
            return Ok(());
        }
        if let Some(settings) = constant {
            for (index, sample) in buffer.iter_mut().enumerate() {
                let input = *sample;
                let wet = process_channel(self.topology, &settings, input, &mut self.left)?;
                *sample = mix_sample(input, wet, mix.value_at(index, frames))?;
            }
            return Ok(());
        }
        let params = VaryingParams::new(vowel_position, formant_shift, throat, frames);
        for (index, sample) in buffer.iter_mut().enumerate() {
            let settings = params.resolve(self, index)?;
            let input = *sample;
            let wet = process_channel(self.topology, &settings, input, &mut self.left)?;
            *sample = mix_sample(input, wet, mix.value_at(index, frames))?;
        }
        Ok(())
    }

    pub(crate) fn process_stereo(
        &mut self,
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let frames = left.len();
        let constant = self.constant_settings(vowel_position, formant_shift, throat)?;
        if frames == 0 {
            return Ok(());
        }
        if let Some(settings) = constant {
            for index in 0..frames {
                let left_input = left[index];
                let right_input = right[index];
                let wet_left =
                    process_channel(self.topology, &settings, left_input, &mut self.left)?;
                let wet_right =
                    process_channel(self.topology, &settings, right_input, &mut self.right)?;
                let mix = mix.value_at(index, frames);
                left[index] = mix_sample(left_input, wet_left, mix)?;
                right[index] = mix_sample(right_input, wet_right, mix)?;
            }
            return Ok(());
        }
        let params = VaryingParams::new(vowel_position, formant_shift, throat, frames);
        for index in 0..frames {
            let settings = params.resolve(self, index)?;
            let left_input = left[index];
            let right_input = right[index];
            let wet_left = process_channel(self.topology, &settings, left_input, &mut self.left)?;
            let wet_right =
                process_channel(self.topology, &settings, right_input, &mut self.right)?;
            let mix = mix.value_at(index, frames);
            left[index] = mix_sample(left_input, wet_left, mix)?;
            right[index] = mix_sample(right_input, wet_right, mix)?;
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        for state in &mut self.left {
            state.reset();
        }
        for state in &mut self.right {
            state.reset();
        }
        self.cached_settings = None;
    }

    fn constant_settings(
        &mut self,
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
    ) -> Result<Option<Settings>, ProcessError> {
        if vowel_position.is_constant() && formant_shift.is_constant() && throat.is_constant() {
            self.resolve_settings(
                vowel_position.start,
                formant_shift.start,
                throat.start,
                None,
                None,
            )
            .map(Some)
        } else {
            Ok(None)
        }
    }

    fn resolve_settings(
        &mut self,
        position: f32,
        shift_cents: f32,
        throat: f32,
        constant_shift: Option<f32>,
        constant_bandwidth_scale: Option<f32>,
    ) -> Result<Settings, ProcessError> {
        if !position.is_finite() || !shift_cents.is_finite() || !throat.is_finite() {
            return Err(ProcessError::non_finite());
        }
        let position_bits = position.to_bits();
        let shift_cents_bits = shift_cents.to_bits();
        let throat_bits = throat.to_bits();
        if let Some(cached) = self.cached_settings
            && cached.position_bits == position_bits
            && cached.shift_cents_bits == shift_cents_bits
            && cached.throat_bits == throat_bits
        {
            return Ok(cached.settings);
        }
        let (first, second, mix) = profile_pair(&self.profiles, position)?;
        let shift = constant_shift.unwrap_or_else(|| crate::ir::cents_to_ratio(shift_cents));
        if !shift.is_finite() || shift <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        let bandwidth_scale =
            constant_bandwidth_scale.unwrap_or_else(|| 2.0_f32.powf(2.0 * (throat - 0.5)));
        let mut settings = Settings {
            coefficients: [SvfCoefficients::default(); FORMANT_BANDS],
            gains: [0.0; FORMANT_BANDS],
            output_gain: 1.0,
        };
        let mut energy = 0.0;
        for (index, ((first_band, second_band), polarity)) in first
            .formants
            .iter()
            .zip(&second.formants)
            .zip(&PARALLEL_POLARITY)
            .enumerate()
        {
            let frequency =
                geometric_lerp(first_band.frequency_hz, second_band.frequency_hz, mix) * shift;
            let bandwidth = geometric_lerp(first_band.bandwidth_hz, second_band.bandwidth_hz, mix)
                * shift
                * bandwidth_scale;
            let gain_db = first_band.gain_db + (second_band.gain_db - first_band.gain_db) * mix;
            if !frequency.is_finite()
                || !bandwidth.is_finite()
                || !gain_db.is_finite()
                || frequency <= 0.0
                || bandwidth <= 0.0
            {
                return Err(ProcessError::InvalidFrequency);
            }
            let frequency = frequency.clamp(20.0, self.sample_rate * 0.45);
            let amplitude = db_to_linear(gain_db);
            if !amplitude.is_finite() {
                return Err(ProcessError::non_finite());
            }
            let q = (frequency / bandwidth.max(1.0)).max(0.1);
            settings.coefficients[index] = match self.topology {
                FormantTopologyDefinition::Parallel => SvfCoefficients::compute(
                    f64::from(self.sample_rate),
                    SvfMode::BandPass,
                    frequency,
                    q,
                    0.0,
                ),
                FormantTopologyDefinition::Cascade => SvfCoefficients::compute(
                    f64::from(self.sample_rate),
                    SvfMode::Peak,
                    frequency,
                    q,
                    CASCADE_GAIN + gain_db,
                ),
            };
            settings.gains[index] = amplitude * *polarity;
            energy += amplitude * amplitude;
        }
        if matches!(self.topology, FormantTopologyDefinition::Parallel) {
            let normalization = 1.0 / energy.sqrt().max(1.0);
            for gain in &mut settings.gains {
                *gain *= normalization;
            }
        } else {
            settings.output_gain = db_to_linear(-CASCADE_GAIN);
        }
        self.cached_settings = Some(CachedSettings {
            position_bits,
            shift_cents_bits,
            throat_bits,
            settings,
        });
        Ok(settings)
    }
}

fn process_channel(
    topology: FormantTopologyDefinition,
    settings: &Settings,
    input: f32,
    states: &mut [SvfFilter; FORMANT_BANDS],
) -> Result<f32, ProcessError> {
    if !input.is_finite() {
        return Err(ProcessError::non_finite());
    }
    let output = match topology {
        FormantTopologyDefinition::Parallel => states
            .iter_mut()
            .zip(&settings.coefficients)
            .zip(&settings.gains)
            .map(|((state, coefficients), gain)| {
                state.process_with_coeffs(input, coefficients) * gain
            })
            .sum(),
        FormantTopologyDefinition::Cascade => {
            let mut value = input;
            for (state, coefficients) in states.iter_mut().zip(&settings.coefficients) {
                value = state.process_with_coeffs(value, coefficients);
            }
            value * settings.output_gain
        }
    };
    if output.is_finite() {
        Ok(output)
    } else {
        Err(ProcessError::non_finite())
    }
}

fn mix_sample(dry: f32, wet: f32, mix: f32) -> Result<f32, ProcessError> {
    if !mix.is_finite() {
        return Err(ProcessError::non_finite());
    }
    let output = dry + (wet - dry) * mix;
    if output.is_finite() {
        Ok(output)
    } else {
        Err(ProcessError::non_finite())
    }
}

#[cfg(test)]
mod tests {
    use super::FormantProcessorRuntime;
    use crate::dsp::{SvfFilter, db_to_linear};
    use crate::ir::{CompiledFormantBand, CompiledFormantProfile};
    use crate::modulation::ValueSpan;
    use sonalloy_schema::definition::FormantTopologyDefinition;

    use super::super::test_support::{
        assert_block_size_and_reset_determinism, rms, sine, span, subspan,
    };

    fn profile(id: &str, base: f32, gain_db: f32) -> CompiledFormantProfile {
        CompiledFormantProfile {
            id: id.to_owned(),
            formants: [
                (base, 60.0, gain_db),
                (base * 2.5, 80.0, gain_db - 3.0),
                (base * 5.0, 100.0, gain_db - 6.0),
                (base * 7.5, 120.0, gain_db - 9.0),
                (base * 10.0, 140.0, gain_db - 12.0),
            ]
            .map(
                |(frequency_hz, bandwidth_hz, gain_db)| CompiledFormantBand {
                    frequency_hz,
                    bandwidth_hz,
                    gain_db,
                },
            ),
        }
    }

    fn profiles() -> [CompiledFormantProfile; 2] {
        [profile("a", 400.0, 0.0), profile("i", 300.0, -2.0)]
    }

    #[test]
    fn vowel_sweep_has_no_periodic_steps() {
        let profiles = profiles();
        let mut runtime =
            FormantProcessorRuntime::new(&profiles, 48_000.0, FormantTopologyDefinition::Parallel)
                .expect("formant prepares");
        let mut buffer = sine(220.0, 24_000, 48_000.0, 0.5, 0.0);
        runtime
            .process_mono(
                ValueSpan::linear(0.0, 1.0),
                span(0.0),
                span(0.5),
                span(1.0),
                &mut buffer,
            )
            .expect("vowel sweep renders");
        let maximum_step = buffer
            .windows(2)
            .map(|window| (window[1] - window[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(maximum_step < 0.08, "maximum sample step {maximum_step}");
    }

    #[test]
    fn cascade_and_parallel_produce_distinct_responses() {
        let profiles = profiles();
        let input = sine(220.0, 4_096, 48_000.0, 0.5, 0.0);
        let mut parallel = input.clone();
        let mut cascade = input;
        FormantProcessorRuntime::new(&profiles, 48_000.0, FormantTopologyDefinition::Parallel)
            .expect("parallel prepares")
            .process_mono(span(0.4), span(0.0), span(0.5), span(1.0), &mut parallel)
            .expect("parallel renders");
        FormantProcessorRuntime::new(&profiles, 48_000.0, FormantTopologyDefinition::Cascade)
            .expect("cascade prepares")
            .process_mono(span(0.4), span(0.0), span(0.5), span(1.0), &mut cascade)
            .expect("cascade renders");
        let difference = parallel
            .iter()
            .zip(&cascade)
            .map(|(left, right)| (left - right).abs())
            .fold(0.0_f32, f32::max);
        assert!(difference > 1.0e-2, "topologies matched: {difference}");
    }

    #[test]
    fn cascade_gain_tracks_profile_band_gain_in_decibels() {
        let sample_rate = 48_000.0_f32;
        for gain_db in [6.0_f32, -12.0, -24.0] {
            let profile = CompiledFormantProfile {
                id: "gain".to_owned(),
                formants: [
                    (1_000.0, 1_000.0, gain_db),
                    (3_000.0, 1_000.0, 0.0),
                    (5_000.0, 1_000.0, 0.0),
                    (7_000.0, 1_000.0, 0.0),
                    (9_000.0, 1_000.0, 0.0),
                ]
                .map(|(frequency_hz, bandwidth_hz, band_gain_db)| {
                    CompiledFormantBand {
                        frequency_hz,
                        bandwidth_hz,
                        gain_db: band_gain_db,
                    }
                }),
            };
            let mut runtime = FormantProcessorRuntime::new(
                std::slice::from_ref(&profile),
                sample_rate,
                FormantTopologyDefinition::Cascade,
            )
            .expect("cascade prepares");
            let settings = runtime
                .resolve_settings(0.0, 0.0, 0.5, None, None)
                .expect("settings resolve");
            let input = sine(1_000.0, 48_000, f64::from(sample_rate), 1.0, 0.0);
            let mut filter = SvfFilter::default();
            let output = input
                .iter()
                .map(|sample| filter.process_with_coeffs(*sample, &settings.coefficients[0]))
                .collect::<Vec<_>>();
            let measured_gain = rms(&output[4_800..]) / rms(&input[4_800..]) * settings.output_gain;
            let target = db_to_linear(gain_db);
            assert!(
                (measured_gain / target - 1.0).abs() < 0.01,
                "gain_db {gain_db}: measured {measured_gain}, target {target}"
            );
        }
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        let profiles = profiles();
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.17).sin() * 0.4)
            .collect();
        let position = ValueSpan::linear(0.0, 1.0);
        let shift = ValueSpan::linear(-1_200.0, 1_200.0);
        let throat = ValueSpan::linear(0.0, 1.0);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 32, 128],
            1.0e-5,
            |_| {
                FormantProcessorRuntime::new(
                    &profiles,
                    48_000.0,
                    FormantTopologyDefinition::Cascade,
                )
                .expect("formant prepares")
            },
            |runtime, buffer, offset, frames| {
                let end = offset + buffer.len();
                runtime
                    .process_mono(
                        subspan(position, offset, end, frames),
                        subspan(shift, offset, end, frames),
                        subspan(throat, offset, end, frames),
                        span(1.0),
                        buffer,
                    )
                    .expect("formant renders");
            },
            FormantProcessorRuntime::reset,
        );
    }
}
