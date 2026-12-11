use crate::compiler::CompiledFormantProfile;
use crate::definition::FormantTopologyDefinition;
use crate::process::{ProcessError, ProcessorFailureKind};
use crate::runtime::formant::{geometric_lerp, profile_pair};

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
}

#[derive(Clone, Copy)]
struct Settings {
    coefficients: [SvfCoefficients; FORMANT_BANDS],
    gains: [f32; FORMANT_BANDS],
    output_gain: f32,
}

impl FormantProcessorRuntime {
    pub(crate) fn new(
        profiles: &[CompiledFormantProfile],
        sample_rate: f32,
        topology: FormantTopologyDefinition,
    ) -> Result<Self, ProcessError> {
        if profiles.is_empty() || profiles.len() > 8 || !sample_rate.is_finite() {
            return Err(invalid_state());
        }
        Ok(Self {
            sample_rate,
            profiles: profiles.to_vec().into_boxed_slice(),
            topology,
            left: [SvfFilter::default(); FORMANT_BANDS],
            right: [SvfFilter::default(); FORMANT_BANDS],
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
        for (index, sample) in buffer.iter_mut().enumerate() {
            let settings = match constant {
                Some(settings) => settings,
                None => self.settings(
                    vowel_position.value_at(index, frames),
                    formant_shift.value_at(index, frames),
                    throat.value_at(index, frames),
                )?,
            };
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
            return Err(invalid_state());
        }
        let frames = left.len();
        let constant = self.constant_settings(vowel_position, formant_shift, throat)?;
        for index in 0..frames {
            let settings = match constant {
                Some(settings) => settings,
                None => self.settings(
                    vowel_position.value_at(index, frames),
                    formant_shift.value_at(index, frames),
                    throat.value_at(index, frames),
                )?,
            };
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
    }

    fn constant_settings(
        &self,
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
    ) -> Result<Option<Settings>, ProcessError> {
        if vowel_position.is_constant() && formant_shift.is_constant() && throat.is_constant() {
            self.settings(vowel_position.start, formant_shift.start, throat.start)
                .map(Some)
        } else {
            Ok(None)
        }
    }

    fn settings(
        &self,
        position: f32,
        shift_cents: f32,
        throat: f32,
    ) -> Result<Settings, ProcessError> {
        if !position.is_finite() || !shift_cents.is_finite() || !throat.is_finite() {
            return Err(non_finite());
        }
        let (first, second, mix) = profile_pair(&self.profiles, position)?;
        let shift = 2.0_f32.powf(shift_cents / 1200.0);
        if !shift.is_finite() || shift <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        let bandwidth_scale = 2.0_f32.powf(2.0 * (throat - 0.5));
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
            let amplitude = 10.0_f32.powf(gain_db / 20.0);
            if !amplitude.is_finite() {
                return Err(non_finite());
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
                    CASCADE_GAIN * amplitude,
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
            settings.output_gain = 10.0_f32.powf(-CASCADE_GAIN / 20.0);
        }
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
        return Err(non_finite());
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
        Err(non_finite())
    }
}

fn mix_sample(dry: f32, wet: f32, mix: f32) -> Result<f32, ProcessError> {
    if !mix.is_finite() {
        return Err(non_finite());
    }
    let output = dry + (wet - dry) * mix;
    if output.is_finite() {
        Ok(output)
    } else {
        Err(non_finite())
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
    use super::FormantProcessorRuntime;
    use crate::compiler::{CompiledFormantBand, CompiledFormantProfile};
    use crate::definition::FormantTopologyDefinition;
    use crate::runtime::modulation::ValueSpan;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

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

    fn sine(frequency_hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency_hz * index as f64 / 48_000.0;
                #[allow(clippy::cast_possible_truncation)]
                {
                    0.5 * phase.sin() as f32
                }
            })
            .collect()
    }

    #[test]
    fn vowel_sweep_has_no_periodic_steps() {
        let profiles = profiles();
        let mut runtime =
            FormantProcessorRuntime::new(&profiles, 48_000.0, FormantTopologyDefinition::Parallel)
                .expect("formant prepares");
        let mut buffer = sine(220.0, 24_000);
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
        let input = sine(220.0, 4_096);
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
    fn process_is_block_size_independent_and_deterministic() {
        let profiles = profiles();
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.17).sin() * 0.4)
            .collect();
        let position = ValueSpan::linear(0.0, 1.0);
        let shift = ValueSpan::linear(-1_200.0, 1_200.0);
        let throat = ValueSpan::linear(0.0, 1.0);
        let frames = input.len();

        let mut whole = input.clone();
        let mut whole_runtime =
            FormantProcessorRuntime::new(&profiles, 48_000.0, FormantTopologyDefinition::Cascade)
                .expect("formant prepares");
        whole_runtime
            .process_mono(position, shift, throat, span(1.0), &mut whole)
            .expect("whole block renders");

        for block_size in [1_usize, 16, 32, 128] {
            let mut split = input.clone();
            let mut split_runtime = FormantProcessorRuntime::new(
                &profiles,
                48_000.0,
                FormantTopologyDefinition::Cascade,
            )
            .expect("formant prepares");
            let mut offset = 0;
            while offset < frames {
                let end = (offset + block_size).min(frames);
                split_runtime
                    .process_mono(
                        subspan(position, offset, end, frames),
                        subspan(shift, offset, end, frames),
                        subspan(throat, offset, end, frames),
                        span(1.0),
                        &mut split[offset..end],
                    )
                    .expect("split block renders");
                offset = end;
            }
            let difference = whole
                .iter()
                .zip(&split)
                .map(|(left, right)| (left - right).abs())
                .fold(0.0_f32, f32::max);
            assert!(difference < 1.0e-5, "block {block_size}: {difference}");
        }

        whole_runtime.reset();
        let mut repeated = input;
        whole_runtime
            .process_mono(position, shift, throat, span(1.0), &mut repeated)
            .expect("reset block renders");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }

    fn subspan(span: ValueSpan, offset: usize, end: usize, frames: usize) -> ValueSpan {
        ValueSpan::linear(span.value_at(offset, frames), span.value_at(end, frames))
    }
}
