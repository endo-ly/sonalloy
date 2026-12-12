use sonalloy_dsp_sys::DspModalResonator;

use crate::compiler::CompiledModal;
use crate::parameter::generator::{
    MODAL_BRIGHTNESS, MODAL_DECAY, MODAL_POSITION, MODAL_STEREO_WIDTH, MODAL_STRUCTURE,
};
use crate::process::{NoteId, ProcessError, ProcessSpec};

use super::super::modulation::LayerGeneratorTargetSpan;
use super::physical_exciter::{
    MIN_PHYSICAL_FREQUENCY_HZ, PhysicalExciterRuntime, valid_physical_frequency,
};
use super::{base_frequencies, ensure_finite, invalid_state, validate_generator_span};

pub(crate) struct ModalRuntime {
    resonator: DspModalResonator,
    exciter: PhysicalExciterRuntime,
    scratch: Vec<f32>,
    sample_rate: f32,
    effective_max_frequency: f32,
    note_id: NoteId,
    velocity: f32,
    excitation_started: bool,
}

impl ModalRuntime {
    pub(super) fn new(compiled: &CompiledModal, spec: ProcessSpec) -> Result<Self, ProcessError> {
        #[allow(clippy::cast_possible_truncation)]
        let sample_rate = spec.sample_rate as f32;
        if !sample_rate.is_finite()
            || sample_rate <= 0.0
            || !compiled.effective_max_frequency.is_finite()
            || compiled.effective_max_frequency <= MIN_PHYSICAL_FREQUENCY_HZ
        {
            return Err(invalid_state());
        }
        let mut resonator =
            DspModalResonator::new().map_err(ProcessError::from_modal_resonator_error)?;
        resonator
            .prepare(spec.sample_rate, compiled.mode_count)
            .map_err(ProcessError::from_modal_resonator_error)?;
        Ok(Self {
            resonator,
            exciter: PhysicalExciterRuntime::new(
                compiled.exciter,
                compiled.layer_hash,
                spec.sample_rate,
            )?,
            scratch: vec![0.0; spec.max_block_size],
            sample_rate,
            effective_max_frequency: compiled.effective_max_frequency,
            note_id: 0,
            velocity: 1.0,
            excitation_started: false,
        })
    }

    /// Start one note. `velocity` is normalized to the inclusive zero-to-one range by the voice.
    pub(super) fn start(&mut self, note_id: NoteId, velocity: f32) -> Result<(), ProcessError> {
        self.reset()?;
        self.note_id = note_id;
        self.velocity = velocity;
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
        let LayerGeneratorTargetSpan::Modal {
            structure,
            brightness,
            decay,
            position,
            stereo_width,
        } = targets
        else {
            return Err(invalid_state());
        };
        #[allow(clippy::cast_possible_truncation)]
        let requested_sample_rate = sample_rate as f32;
        if mono.len() < frames
            || left.len() < frames
            || right.len() < frames
            || self.scratch.len() < frames
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
            || requested_sample_rate.total_cmp(&self.sample_rate).is_ne()
        {
            return Err(invalid_state());
        }
        validate_generator_span(structure, MODAL_STRUCTURE)?;
        validate_generator_span(brightness, MODAL_BRIGHTNESS)?;
        validate_generator_span(decay, MODAL_DECAY)?;
        validate_generator_span(position, MODAL_POSITION)?;
        validate_generator_span(stereo_width, MODAL_STEREO_WIDTH)?;
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        if !valid_physical_frequency(base_start, self.effective_max_frequency)
            || !valid_physical_frequency(base_end, self.effective_max_frequency)
        {
            return Err(ProcessError::InvalidFrequency);
        }
        if !self.excitation_started {
            self.exciter.start(self.note_id, self.velocity, 0);
            self.excitation_started = true;
        }
        self.exciter.render(frames, &mut self.scratch[..frames])?;
        self.resonator
            .process_ramp(
                base_start,
                base_end,
                structure.start,
                structure.end,
                brightness.start,
                brightness.end,
                decay.start,
                decay.end,
                position.start,
                position.end,
                stereo_width.start,
                stereo_width.end,
                &self.scratch[..frames],
                &mut left[..frames],
                &mut right[..frames],
            )
            .map_err(ProcessError::from_modal_resonator_error)?;
        for ((mono, left), right) in mono[..frames]
            .iter_mut()
            .zip(&left[..frames])
            .zip(&right[..frames])
        {
            *mono = f32::midpoint(*left, *right);
        }
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])?;
        ensure_finite(&mono[..frames])
    }

    pub(super) fn reset(&mut self) -> Result<(), ProcessError> {
        self.resonator
            .reset()
            .map_err(ProcessError::from_modal_resonator_error)?;
        self.exciter.reset();
        self.scratch.fill(0.0);
        self.excitation_started = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{CompiledModal, LayerGeneratorTargetSpan, ModalRuntime};
    use crate::compiler::{CompiledModalParameters, CompiledPhysicalExciter};
    use crate::parameter::ParameterHandle;
    use crate::process::{ProcessError, ProcessSpec};
    use crate::runtime::modulation::ValueSpan;

    fn compiled() -> CompiledModal {
        CompiledModal {
            exciter: CompiledPhysicalExciter::Impulse,
            mode_count: 8,
            parameters: CompiledModalParameters {
                structure: ParameterHandle::new(0),
                brightness: ParameterHandle::new(1),
                decay: ParameterHandle::new(2),
                position: ParameterHandle::new(3),
                stereo_width: ParameterHandle::new(4),
            },
            layer_hash: 7,
            effective_max_frequency: 21_600.0,
        }
    }

    fn targets(position: f32, stereo_width: f32) -> LayerGeneratorTargetSpan {
        LayerGeneratorTargetSpan::Modal {
            structure: ValueSpan::linear(0.5, 0.5),
            brightness: ValueSpan::linear(0.5, 0.5),
            decay: ValueSpan::linear(0.5, 0.5),
            position: ValueSpan::linear(position, position),
            stereo_width: ValueSpan::linear(stereo_width, stereo_width),
        }
    }

    fn render(
        runtime: &mut ModalRuntime,
        frames: usize,
        note_number: u8,
        targets: &LayerGeneratorTargetSpan,
    ) -> (Vec<f32>, Vec<f32>) {
        let mut mono = vec![0.0; frames];
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        runtime
            .render(
                frames,
                note_number,
                0.0,
                0.0,
                48_000.0,
                targets,
                &mut mono,
                &mut left,
                &mut right,
            )
            .expect("render");
        (left, right)
    }

    #[test]
    fn modal_is_finite_stereo_and_reset_repeats() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("spec");
        let mut runtime = ModalRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0).expect("start");
        let (first, first_right) = render(&mut runtime, 257, 69, &targets(0.15, 0.6));
        assert!(first.iter().all(|sample| sample.is_finite()));
        assert!(
            first
                .iter()
                .zip(&first_right)
                .any(|(left, right)| left.to_bits() != right.to_bits())
        );
        runtime.start(3, 1.0).expect("restart");
        let (second, second_right) = render(&mut runtime, 257, 69, &targets(0.15, 0.6));
        assert_eq!(first, second);
        assert_eq!(first_right, second_right);
    }

    #[test]
    fn modal_rejects_frequency_outside_the_physical_contract() {
        let spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("spec");
        let mut runtime = ModalRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0).expect("start");
        let mut mono = [0.0; 64];
        let mut left = [0.0; 64];
        let mut right = [0.0; 64];
        assert_eq!(
            runtime.render(
                64,
                127,
                1_200.0,
                1_200.0,
                48_000.0,
                &targets(0.15, 0.6),
                &mut mono,
                &mut left,
                &mut right,
            ),
            Err(ProcessError::InvalidFrequency)
        );
    }

    #[test]
    fn stereo_width_controls_the_side_signal() {
        let spec = ProcessSpec::new(48_000.0, 4_096, 0, 2).expect("spec");
        let side_energy = |width: f32| {
            let mut runtime = ModalRuntime::new(&compiled(), spec).expect("runtime");
            runtime.start(3, 1.0).expect("start");
            let (left, right) = render(&mut runtime, 4_096, 69, &targets(0.15, width));
            left.iter()
                .zip(&right)
                .map(|(left, right)| (left - right) * (left - right))
                .sum::<f32>()
        };
        assert!(side_energy(1.0) > side_energy(0.0));
    }
}
