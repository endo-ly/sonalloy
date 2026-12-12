use std::sync::Arc;

use crate::compiler::{CompiledWavetable, PreparedWavetable};
use crate::definition::PhaseMode;
use crate::parameter::generator::{UNISON_DETUNE, UNISON_SPREAD, WAVETABLE_POSITION};
use crate::process::{NoteId, ProcessError, ProcessSpec};

use super::super::dsp::octave_band_blend;
use super::super::interpolation::cubic_interpolate;
use super::super::mix::mix_component;
use super::super::modulation::{LayerGeneratorTargetSpan, ValueSpan};
use super::{
    base_frequencies, deterministic_phase, ensure_finite, initial_phase, validate_generator_span,
};

struct WavetableComponentRuntime {
    phase: f32,
}

pub(crate) struct WavetableRuntime {
    components: Vec<WavetableComponentRuntime>,
    prepared: Option<Arc<PreparedWavetable>>,
    phase_mode: PhaseMode,
    phase: f32,
    effective_max_frequency: f32,
    unison: Arc<crate::compiler::CompiledUnison>,
}

impl WavetableRuntime {
    pub(super) fn new(
        compiled: &CompiledWavetable,
        _spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let voices = compiled.unison.detune_distribution.len();
        if voices == 0
            || compiled.unison.phase_distribution.len() != voices
            || !compiled.effective_max_frequency.is_finite()
            || compiled.effective_max_frequency <= 0.0
        {
            return Err(ProcessError::invalid_state());
        }
        let components = compiled
            .unison
            .phase_distribution
            .iter()
            .map(|offset| WavetableComponentRuntime {
                phase: initial_phase(compiled.phase, *offset),
            })
            .collect();
        Ok(Self {
            components,
            prepared: compiled.prepared.clone(),
            phase_mode: compiled.phase_mode,
            phase: compiled.phase,
            effective_max_frequency: compiled.effective_max_frequency,
            unison: Arc::clone(&compiled.unison),
        })
    }

    pub(super) fn carry_over_free_run_phases(&mut self, previous: &Self) {
        if self.phase_mode != PhaseMode::FreeRun {
            return;
        }
        for (current, previous) in self.components.iter_mut().zip(&previous.components) {
            current.phase = previous.phase;
        }
    }

    pub(super) fn start(
        &mut self,
        note_id: NoteId,
        layer_index: usize,
    ) -> Result<(), ProcessError> {
        if self.prepared.is_none() {
            return Err(ProcessError::invalid_state());
        }
        match self.phase_mode {
            PhaseMode::Reset => self.reset(),
            PhaseMode::FreeRun => {}
            PhaseMode::RandomDeterministic => {
                for (index, component) in self.components.iter_mut().enumerate() {
                    component.phase = initial_phase(
                        deterministic_phase(note_id, layer_index, index),
                        self.unison.phase_distribution[index],
                    );
                }
            }
        }
        Ok(())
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
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if frames == 0 {
            return Ok(());
        }
        let LayerGeneratorTargetSpan::Wavetable {
            position,
            unison_detune,
            unison_spread,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        let prepared = self
            .prepared
            .as_ref()
            .ok_or_else(ProcessError::invalid_state)?;
        if prepared.frame_count == 0
            || prepared.bands.is_empty()
            || prepared
                .bands
                .iter()
                .any(|band| band.frames.len() != prepared.frame_count)
        {
            return Err(ProcessError::invalid_state());
        }
        validate_generator_span(position, WAVETABLE_POSITION)?;
        let detune = unison_detune.unwrap_or(ValueSpan::linear(0.0, 0.0));
        let spread = unison_spread.unwrap_or(ValueSpan::linear(0.0, 0.0));
        validate_generator_span(&detune, UNISON_DETUNE)?;
        validate_generator_span(&spread, UNISON_SPREAD)?;
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        let max_frequency = self.effective_max_frequency;

        if self.components.len() == 1 {
            let component = self
                .components
                .first_mut()
                .ok_or_else(ProcessError::invalid_state)?;
            render_component(
                frames,
                base_start,
                base_end,
                self.unison.detune_distribution[0],
                &detune,
                position,
                sample_rate,
                max_frequency,
                prepared,
                &mut component.phase,
                mono,
            )?;
            return ensure_finite(&mono[..frames]);
        }

        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        for index in 0..self.components.len() {
            let distribution = *self
                .unison
                .detune_distribution
                .get(index)
                .ok_or_else(ProcessError::invalid_state)?;
            let pan = *self
                .unison
                .pan_distribution
                .get(index)
                .ok_or_else(ProcessError::invalid_state)?;
            let component = self
                .components
                .get_mut(index)
                .ok_or_else(ProcessError::invalid_state)?;
            render_component(
                frames,
                base_start,
                base_end,
                distribution,
                &detune,
                position,
                sample_rate,
                max_frequency,
                prepared,
                &mut component.phase,
                mono,
            )?;
            mix_component(
                &mono[..frames],
                &mut left[..frames],
                &mut right[..frames],
                pan,
                spread,
                self.unison.normalization,
            );
        }
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])
    }

    pub(super) fn reset(&mut self) {
        for (component, offset) in self
            .components
            .iter_mut()
            .zip(self.unison.phase_distribution.iter().copied())
        {
            component.phase = initial_phase(self.phase, offset);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_component(
    frames: usize,
    base_start: f32,
    base_end: f32,
    distribution: f32,
    detune: &ValueSpan,
    position: &ValueSpan,
    sample_rate: f64,
    max_frequency: f32,
    prepared: &PreparedWavetable,
    phase: &mut f32,
    output: &mut [f32],
) -> Result<(), ProcessError> {
    if output.len() < frames
        || !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !max_frequency.is_finite()
        || max_frequency <= 0.0
    {
        return Err(ProcessError::invalid_state());
    }
    for (index, sample) in output.iter_mut().take(frames).enumerate() {
        let base = ValueSpan::linear(base_start, base_end).value_at(index, frames);
        let current_detune = detune.value_at(index, frames);
        let frequency = component_frequency(base, distribution, current_detune, max_frequency)?;
        let current_position = position.value_at(index, frames);
        *sample = read_sample(
            prepared,
            *phase,
            frequency,
            current_position,
            sample_rate,
            max_frequency,
        )?;
        #[allow(clippy::cast_possible_truncation)]
        let increment = (f64::from(frequency) / sample_rate) as f32;
        *phase = (*phase + increment).rem_euclid(1.0);
    }
    Ok(())
}

fn read_sample(
    prepared: &PreparedWavetable,
    phase: f32,
    frequency: f32,
    position: f32,
    sample_rate: f64,
    max_frequency: f32,
) -> Result<f32, ProcessError> {
    if !phase.is_finite()
        || !frequency.is_finite()
        || frequency <= 0.0
        || !position.is_finite()
        || !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !max_frequency.is_finite()
        || max_frequency <= 0.0
    {
        return Err(ProcessError::InvalidFrequency);
    }
    let (lower_band, upper_band, band_fraction) = select_band(prepared, frequency, max_frequency)?;
    let (left_frame, right_frame, frame_fraction) = select_frame(prepared, position)?;
    let lower_left = interpolate_frame(prepared, lower_band, left_frame, phase)?;
    let lower_right = interpolate_frame(prepared, lower_band, right_frame, phase)?;
    let upper_left = interpolate_frame(prepared, upper_band, left_frame, phase)?;
    let upper_right = interpolate_frame(prepared, upper_band, right_frame, phase)?;
    let lower = lower_left + (lower_right - lower_left) * frame_fraction;
    let upper = upper_left + (upper_right - upper_left) * frame_fraction;
    let output = lower + (upper - lower) * band_fraction;
    if output.is_finite() {
        Ok(output)
    } else {
        Err(ProcessError::non_finite())
    }
}

fn select_band(
    prepared: &PreparedWavetable,
    frequency: f32,
    max_frequency: f32,
) -> Result<(usize, usize, f32), ProcessError> {
    if prepared.bands.is_empty() {
        return Err(ProcessError::invalid_state());
    }
    let budget = f64::from(max_frequency) / f64::from(frequency).max(1.0);
    let mut safe_index = 0;
    for (index, band) in prepared.bands.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let limit = band.max_harmonic as f64;
        if limit <= budget {
            safe_index = index;
        }
    }
    if safe_index == 0 {
        return Ok((0, 0, 0.0));
    }
    let safe_limit = prepared
        .bands
        .get(safe_index)
        .ok_or_else(ProcessError::invalid_state)?
        .max_harmonic;
    if safe_limit == 0 {
        return Err(ProcessError::invalid_state());
    }
    #[allow(clippy::cast_precision_loss)]
    let margin = (budget / safe_limit as f64).max(1.0).log2();
    Ok(octave_band_blend(safe_index, margin))
}

fn select_frame(
    prepared: &PreparedWavetable,
    position: f32,
) -> Result<(usize, usize, f32), ProcessError> {
    if !position.is_finite() || !(0.0..=1.0).contains(&position) {
        return Err(ProcessError::InvalidEventValue);
    }
    if prepared.frame_count == 1 {
        return Ok((0, 0, 0.0));
    }
    #[allow(clippy::cast_precision_loss)]
    let frame_position = position * (prepared.frame_count - 1) as f32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let left = frame_position.floor() as usize;
    let right = (left + 1).min(prepared.frame_count - 1);
    Ok((left, right, frame_position.fract()))
}

fn interpolate_frame(
    prepared: &PreparedWavetable,
    band_index: usize,
    frame_index: usize,
    phase: f32,
) -> Result<f32, ProcessError> {
    let band = prepared
        .bands
        .get(band_index)
        .ok_or_else(ProcessError::invalid_state)?;
    let frame = band
        .frames
        .get(frame_index)
        .ok_or_else(ProcessError::invalid_state)?;
    #[allow(clippy::cast_precision_loss)]
    let table_position = phase.rem_euclid(1.0) * prepared.frame_length as f32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let base = table_position.floor() as usize;
    let fraction = table_position.fract();
    let samples = &frame.guarded_samples;
    let offset = base
        .checked_add(1)
        .ok_or_else(ProcessError::invalid_state)?;
    let p0 = *samples
        .get(
            offset
                .checked_sub(1)
                .ok_or_else(ProcessError::invalid_state)?,
        )
        .ok_or_else(ProcessError::invalid_state)?;
    let p1 = *samples
        .get(offset)
        .ok_or_else(ProcessError::invalid_state)?;
    let p2 = *samples
        .get(offset + 1)
        .ok_or_else(ProcessError::invalid_state)?;
    let p3 = *samples
        .get(offset + 2)
        .ok_or_else(ProcessError::invalid_state)?;
    let output = cubic_interpolate(p0, p1, p2, p3, fraction);
    if output.is_finite() {
        Ok(output)
    } else {
        Err(ProcessError::non_finite())
    }
}

fn component_frequency(
    base: f32,
    distribution: f32,
    detune: f32,
    max_frequency: f32,
) -> Result<f32, ProcessError> {
    if !base.is_finite()
        || base <= 0.0
        || !distribution.is_finite()
        || !detune.is_finite()
        || !max_frequency.is_finite()
        || max_frequency <= 0.0
    {
        return Err(ProcessError::InvalidFrequency);
    }
    let ratio = 2.0_f32.powf(distribution * detune / 1200.0);
    let frequency = base * ratio;
    if !frequency.is_finite() || frequency <= 0.0 {
        return Err(ProcessError::InvalidFrequency);
    }
    Ok(frequency.clamp(f32::MIN_POSITIVE, max_frequency))
}

#[cfg(test)]
mod tests {
    use super::{select_band, select_frame};
    use crate::compiler::PreparedWavetable;

    #[test]
    fn frame_position_selects_the_last_frame_at_one() {
        let prepared = PreparedWavetable {
            frame_length: 64,
            frame_count: 3,
            bands: Vec::new().into_boxed_slice(),
            source_metadata: crate::compiler::WavetableSourceMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(16),
                source_frames: 192,
            },
        };
        assert_eq!(
            select_frame(&prepared, 0.0).expect("first frame"),
            (0, 1, 0.0)
        );
        assert_eq!(
            select_frame(&prepared, 1.0).expect("last frame"),
            (2, 2, 0.0)
        );
    }

    #[test]
    fn band_selection_crossfades_only_near_a_safe_band_boundary() {
        let prepared = PreparedWavetable {
            frame_length: 64,
            frame_count: 1,
            bands: [8_usize, 16, 32]
                .into_iter()
                .map(|max_harmonic| crate::compiler::PreparedWavetableBand {
                    max_harmonic,
                    frames: Vec::new().into_boxed_slice(),
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            source_metadata: crate::compiler::WavetableSourceMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(16),
                source_frames: 64,
            },
        };
        let max_frequency = 48_000.0_f32 * 0.45;
        let safe_boundary = max_frequency / 16.0;
        assert_eq!(
            select_band(&prepared, safe_boundary, max_frequency).expect("safe boundary"),
            (0, 1, 0.0)
        );
        let half_step_higher = safe_boundary / 2.0_f32.powf(0.75 / 12.0);
        let (primary, secondary, mix) =
            select_band(&prepared, half_step_higher, max_frequency).expect("crossfade");
        assert_eq!((primary, secondary), (0, 1));
        assert!((mix - 0.5).abs() < 0.01, "mix was {mix}");
        let band_center = max_frequency / 24.0;
        assert_eq!(
            select_band(&prepared, band_center, max_frequency).expect("band center"),
            (1, 1, 0.0)
        );
        assert_eq!(
            select_band(&prepared, max_frequency / 40.0, max_frequency).expect("wide band"),
            (2, 2, 0.0)
        );
    }
}
