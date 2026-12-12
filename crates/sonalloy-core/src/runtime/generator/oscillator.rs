use std::sync::Arc;

use sonalloy_dsp_sys::{DspOscillator, DspOscillatorWaveform, DspVariableOscillator};

use crate::compiler::{CompiledOscillator, CompiledOscillatorBackend, CompiledUnison};
use crate::definition::{NonlinearScopeDefinition, OscillatorWaveform, PhaseMode};
use crate::parameter::generator::{
    OSCILLATOR_FEEDBACK, PHASE_DISTORTION, PULSE_WIDTH, SYNC_RATIO, UNISON_DETUNE, UNISON_SPREAD,
    WAVEFOLD, WAVESHAPE,
};
use crate::process::NoteId;
use crate::process::{ProcessError, ProcessSpec};

use super::super::dsp::{
    Adaa1State, Adaa2State, DcBlocker, MonoOversampler, OversamplingFactor, SinWavefolder,
    TanhShaper,
};
use super::super::mix::mix_component;
use super::super::modulation::LayerGeneratorTargetSpan;
use super::super::modulation::ValueSpan;
use super::{
    base_frequencies, deterministic_phase, ensure_finite, initial_phase, validate_generator_span,
};

enum OscillatorComponentRuntime {
    Basic(DspOscillator),
    HardSync(DspVariableOscillator),
    PhaseDomain(PhaseDomainOscillatorComponent),
}

struct PhaseDomainOscillatorComponent {
    phase: f32,
    previous_output: f32,
}

struct WavefolderStage {
    adaa: Adaa2State,
    oversampler: Box<MonoOversampler>,
}

enum WavefolderRuntime {
    PostMix {
        left: WavefolderStage,
        right: Option<WavefolderStage>,
    },
    PerVoice(Vec<WavefolderStage>),
}

struct WaveshaperStage {
    adaa: Adaa1State,
    dc_blocker: DcBlocker,
}

enum WaveshaperRuntime {
    PostMix {
        left: WaveshaperStage,
        right: Option<WaveshaperStage>,
    },
    PerVoice(Vec<WaveshaperStage>),
}

pub(crate) struct OscillatorRuntime {
    components: Vec<OscillatorComponentRuntime>,
    backend: CompiledOscillatorBackend,
    waveform: OscillatorWaveform,
    phase_mode: PhaseMode,
    phase: f32,
    unison: Arc<CompiledUnison>,
    parameters: crate::compiler::CompiledOscillatorParameters,
    nonlinear_scope: NonlinearScopeDefinition,
    waveshaper: Option<WaveshaperRuntime>,
    wavefolder: Option<WavefolderRuntime>,
    dc_blocker: Option<[DcBlocker; 2]>,
}

impl OscillatorRuntime {
    pub(super) fn new(
        compiled: &CompiledOscillator,
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let voices = compiled.unison.detune_distribution.len();
        if voices == 0 || compiled.unison.phase_distribution.len() != voices {
            return Err(ProcessError::invalid_state());
        }
        let mut components = Vec::with_capacity(voices);
        for index in 0..voices {
            let component = match compiled.backend {
                CompiledOscillatorBackend::Basic => {
                    let mut oscillator =
                        DspOscillator::new().map_err(ProcessError::from_dsp_error)?;
                    oscillator
                        .prepare(spec.sample_rate, native_waveform(compiled.waveform))
                        .map_err(ProcessError::from_dsp_error)?;
                    oscillator
                        .reset_phase(initial_phase(
                            compiled.phase,
                            compiled.unison.phase_distribution[index],
                        ))
                        .map_err(ProcessError::from_dsp_error)?;
                    OscillatorComponentRuntime::Basic(oscillator)
                }
                CompiledOscillatorBackend::VariableShapeSync { .. } => {
                    let mut oscillator =
                        DspVariableOscillator::new().map_err(ProcessError::from_dsp_error)?;
                    oscillator
                        .prepare(spec.sample_rate, native_waveform(compiled.waveform))
                        .map_err(ProcessError::from_dsp_error)?;
                    oscillator
                        .reset_phase(initial_phase(
                            compiled.phase,
                            compiled.unison.phase_distribution[index],
                        ))
                        .map_err(ProcessError::from_dsp_error)?;
                    OscillatorComponentRuntime::HardSync(oscillator)
                }
                CompiledOscillatorBackend::PhaseDomain => {
                    OscillatorComponentRuntime::PhaseDomain(PhaseDomainOscillatorComponent {
                        phase: initial_phase(
                            compiled.phase,
                            compiled.unison.phase_distribution[index],
                        ),
                        previous_output: 0.0,
                    })
                }
            };
            components.push(component);
        }
        let waveshaper =
            compiled.parameters.waveshape.is_some().then(|| {
                WaveshaperRuntime::new(spec.sample_rate, voices, compiled.nonlinear_scope)
            });
        let wavefolder = compiled
            .parameters
            .wavefold
            .is_some()
            .then(|| WavefolderRuntime::new(voices, compiled.nonlinear_scope));
        let dc_blocker = compiled
            .dc_blocker
            .then(|| [DcBlocker::new(spec.sample_rate, 10.0); 2]);
        Ok(Self {
            components,
            backend: compiled.backend,
            waveform: compiled.waveform,
            phase_mode: compiled.phase_mode,
            phase: compiled.phase,
            unison: Arc::clone(&compiled.unison),
            parameters: compiled.parameters,
            nonlinear_scope: compiled.nonlinear_scope,
            waveshaper,
            wavefolder,
            dc_blocker,
        })
    }

    pub(super) fn start(
        &mut self,
        note_id: NoteId,
        layer_index: usize,
    ) -> Result<(), ProcessError> {
        match self.phase_mode {
            PhaseMode::Reset => self.reset()?,
            PhaseMode::FreeRun => self.reset_stage_state(),
            PhaseMode::RandomDeterministic => self
                .restart_phases(|sub_index| deterministic_phase(note_id, layer_index, sub_index))?,
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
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
        let LayerGeneratorTargetSpan::Oscillator {
            pulse_width,
            sync_ratio,
            waveshape,
            phase_distortion,
            wavefold,
            oscillator_feedback,
            unison_detune,
            unison_spread,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        let sync_ratio = match self.backend {
            CompiledOscillatorBackend::Basic | CompiledOscillatorBackend::PhaseDomain => None,
            CompiledOscillatorBackend::VariableShapeSync { .. } => {
                Some(sync_ratio.ok_or_else(ProcessError::invalid_state)?)
            }
        };
        let phase_distortion = if self.parameters.phase_distortion.is_some() {
            Some(phase_distortion.ok_or_else(ProcessError::invalid_state)?)
        } else {
            None
        };
        let oscillator_feedback = if self.parameters.oscillator_feedback.is_some() {
            Some(oscillator_feedback.ok_or_else(ProcessError::invalid_state)?)
        } else {
            None
        };
        let wavefold = if self.wavefolder.is_some() {
            Some(wavefold.ok_or_else(ProcessError::invalid_state)?)
        } else {
            None
        };
        let waveshape = if self.waveshaper.is_some() {
            Some(waveshape.ok_or_else(ProcessError::invalid_state)?)
        } else {
            None
        };
        if let Some(amount) = phase_distortion {
            validate_generator_span(&amount, PHASE_DISTORTION)?;
        }
        if let Some(amount) = oscillator_feedback {
            validate_generator_span(&amount, OSCILLATOR_FEEDBACK)?;
        }
        if let Some(amount) = wavefold {
            validate_generator_span(&amount, WAVEFOLD)?;
        }
        if let Some(amount) = waveshape {
            validate_generator_span(&amount, WAVESHAPE)?;
        }
        let detune = unison_detune.unwrap_or(ValueSpan::linear(0.0, 0.0));
        let spread = unison_spread.unwrap_or(ValueSpan::linear(0.0, 0.0));
        validate_generator_span(&detune, UNISON_DETUNE)?;
        validate_generator_span(&spread, UNISON_SPREAD)?;
        if let Some(ratio) = sync_ratio {
            validate_generator_span(&ratio, SYNC_RATIO)?;
        }
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        let pulse_width = if matches!(self.waveform, OscillatorWaveform::Pulse { .. }) {
            pulse_width.ok_or_else(ProcessError::invalid_state)?
        } else {
            ValueSpan::linear(0.5, 0.5)
        };
        validate_generator_span(&pulse_width, PULSE_WIDTH)?;

        if self.unison.detune_distribution.len() == 1 {
            let position = self
                .unison
                .detune_distribution
                .first()
                .copied()
                .ok_or_else(ProcessError::invalid_state)?;
            let (start_master, end_master) = component_frequency(
                base_start,
                base_end,
                position,
                detune,
                sample_rate,
                self.backend,
            )?;
            let slave = sync_ratio
                .map(|ratio| {
                    Ok((
                        clamp_frequency(start_master * ratio.start, sample_rate, self.backend)?,
                        clamp_frequency(end_master * ratio.end, sample_rate, self.backend)?,
                    ))
                })
                .transpose()?;
            self.render_component_or_phase_domain(
                0,
                frames,
                start_master,
                end_master,
                slave.map(|value| value.0),
                slave.map(|value| value.1),
                pulse_width,
                phase_distortion,
                oscillator_feedback,
                sample_rate,
                mono,
            )?;
            if let Some(amount) = waveshape {
                self.apply_waveshaping_mono(amount, &mut mono[..frames])?;
            }
            if let Some(amount) = wavefold {
                self.apply_wavefold_mono(amount, &mut mono[..frames])?;
            }
            if self.dc_blocker.is_some() {
                self.apply_dc_blocker_mono(&mut mono[..frames])?;
            }
            return ensure_finite(&mono[..frames]);
        }

        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        for index in 0..self.unison.detune_distribution.len() {
            let (start_master, end_master) = component_frequency(
                base_start,
                base_end,
                self.unison.detune_distribution[index],
                detune,
                sample_rate,
                self.backend,
            )?;
            let slave = sync_ratio
                .map(|ratio| {
                    Ok((
                        clamp_frequency(start_master * ratio.start, sample_rate, self.backend)?,
                        clamp_frequency(end_master * ratio.end, sample_rate, self.backend)?,
                    ))
                })
                .transpose()?;
            self.render_component_or_phase_domain(
                index,
                frames,
                start_master,
                end_master,
                slave.map(|value| value.0),
                slave.map(|value| value.1),
                pulse_width,
                phase_distortion,
                oscillator_feedback,
                sample_rate,
                mono,
            )?;
            if matches!(self.nonlinear_scope, NonlinearScopeDefinition::PerVoice) {
                if let Some(amount) = waveshape {
                    self.apply_waveshaping_voice(index, amount, &mut mono[..frames])?;
                }
                if let Some(amount) = wavefold {
                    self.apply_wavefold_voice(index, amount, &mut mono[..frames])?;
                }
            }
            if !mix_component(
                frames,
                mono,
                &mut left[..frames],
                &mut right[..frames],
                self.unison.pan_distribution[index],
                spread,
                self.unison.normalization,
            ) {
                return Err(ProcessError::invalid_state());
            }
        }
        if matches!(self.nonlinear_scope, NonlinearScopeDefinition::PostMix) {
            if let Some(amount) = waveshape {
                self.apply_waveshaping_stereo(amount, &mut left[..frames], &mut right[..frames])?;
            }
            if let Some(amount) = wavefold {
                self.apply_wavefold_stereo(amount, &mut left[..frames], &mut right[..frames])?;
            }
        }
        if self.dc_blocker.is_some() {
            self.apply_dc_blocker_stereo(&mut left[..frames], &mut right[..frames])?;
        }
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])
    }

    #[allow(clippy::too_many_arguments)]
    fn render_component_or_phase_domain(
        &mut self,
        index: usize,
        frames: usize,
        start_master: f32,
        end_master: f32,
        start_slave: Option<f32>,
        end_slave: Option<f32>,
        pulse_width: ValueSpan,
        phase_distortion: Option<ValueSpan>,
        oscillator_feedback: Option<ValueSpan>,
        sample_rate: f64,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        if matches!(self.backend, CompiledOscillatorBackend::PhaseDomain) {
            self.render_phase_domain_component(
                index,
                frames,
                start_master,
                end_master,
                phase_distortion,
                oscillator_feedback,
                sample_rate,
                output,
            )
        } else {
            self.render_component(
                index,
                frames,
                start_master,
                end_master,
                start_slave,
                end_slave,
                pulse_width,
                output,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_phase_domain_component(
        &mut self,
        index: usize,
        frames: usize,
        start_frequency: f32,
        end_frequency: f32,
        phase_distortion: Option<ValueSpan>,
        oscillator_feedback: Option<ValueSpan>,
        sample_rate: f64,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let component = self
            .components
            .get_mut(index)
            .ok_or_else(ProcessError::invalid_state)?;
        let OscillatorComponentRuntime::PhaseDomain(component) = component else {
            return Err(ProcessError::invalid_state());
        };
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        #[allow(clippy::cast_possible_truncation)]
        let sample_rate = sample_rate as f32;
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        for (index, sample) in output[..frames].iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let position = index as f32 / frames as f32;
            let frequency = start_frequency + (end_frequency - start_frequency) * position;
            if !frequency.is_finite() || frequency <= 0.0 {
                return Err(ProcessError::InvalidFrequency);
            }
            if !component.previous_output.is_finite() {
                return Err(ProcessError::non_finite());
            }
            let feedback_phase = oscillator_feedback.map_or(0.0, |amount| {
                (component.previous_output * amount.value_at(index, frames) * 2.5).tanh() * 0.25
            });
            if !feedback_phase.is_finite() {
                return Err(ProcessError::non_finite());
            }
            let read_phase = (component.phase + feedback_phase).rem_euclid(1.0);
            let phase = phase_distortion.map_or(read_phase, |amount| {
                phase_distortion_phase(read_phase, amount.value_at(index, frames))
            });
            let value = (phase * std::f32::consts::TAU).sin();
            if !value.is_finite() {
                return Err(ProcessError::non_finite());
            }
            *sample = value;
            component.previous_output = value;
            component.phase = (component.phase + frequency / sample_rate).rem_euclid(1.0);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_component(
        &mut self,
        index: usize,
        frames: usize,
        start_master: f32,
        end_master: f32,
        start_slave: Option<f32>,
        end_slave: Option<f32>,
        pulse_width: ValueSpan,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let component = self
            .components
            .get_mut(index)
            .ok_or_else(ProcessError::invalid_state)?;
        let result = match component {
            OscillatorComponentRuntime::Basic(oscillator) => {
                if let OscillatorWaveform::Pulse { .. } = self.waveform {
                    if same_value(start_master, end_master)
                        && same_value(pulse_width.start, pulse_width.end)
                    {
                        oscillator.process_with_pulse_width(
                            start_master,
                            pulse_width.start,
                            &mut output[..frames],
                        )
                    } else {
                        oscillator.process_ramp_with_pulse_width(
                            start_master,
                            end_master,
                            pulse_width.start,
                            pulse_width.end,
                            &mut output[..frames],
                        )
                    }
                } else if same_value(start_master, end_master) {
                    oscillator.process(start_master, &mut output[..frames])
                } else {
                    oscillator.process_ramp(start_master, end_master, &mut output[..frames])
                }
            }
            OscillatorComponentRuntime::HardSync(oscillator) => {
                let (start_slave, end_slave) = (
                    start_slave.ok_or_else(ProcessError::invalid_state)?,
                    end_slave.ok_or_else(ProcessError::invalid_state)?,
                );
                if same_value(start_master, end_master)
                    && same_value(start_slave, end_slave)
                    && same_value(pulse_width.start, pulse_width.end)
                {
                    oscillator.process(
                        start_master,
                        start_slave,
                        pulse_width.start,
                        &mut output[..frames],
                    )
                } else {
                    oscillator.process_ramp(
                        start_master,
                        end_master,
                        start_slave,
                        end_slave,
                        pulse_width.start,
                        pulse_width.end,
                        &mut output[..frames],
                    )
                }
            }
            OscillatorComponentRuntime::PhaseDomain(_) => return Err(ProcessError::invalid_state()),
        };
        result.map_err(ProcessError::from_dsp_error)?;
        ensure_finite(&output[..frames])
    }

    fn apply_waveshaping_mono(
        &mut self,
        amount: ValueSpan,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let waveshaper = self
            .waveshaper
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        waveshaper.stage_mut(0)?.process(amount, output)
    }

    fn apply_waveshaping_stereo(
        &mut self,
        amount: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        let waveshaper = self
            .waveshaper
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        let WaveshaperRuntime::PostMix {
            left: left_stage,
            right: right_stage,
        } = waveshaper
        else {
            return Err(ProcessError::invalid_state());
        };
        left_stage.process(amount, left)?;
        right_stage
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?
            .process(amount, right)
    }

    fn apply_waveshaping_voice(
        &mut self,
        index: usize,
        amount: ValueSpan,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let waveshaper = self
            .waveshaper
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        waveshaper.stage_mut(index)?.process(amount, output)
    }

    fn apply_wavefold_mono(
        &mut self,
        amount: ValueSpan,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let wavefolder = self
            .wavefolder
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        wavefolder.stage_mut(0)?.process(amount, output);
        Ok(())
    }

    fn apply_wavefold_stereo(
        &mut self,
        amount: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        let wavefolder = self
            .wavefolder
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        let WavefolderRuntime::PostMix {
            left: left_stage,
            right: right_stage,
        } = wavefolder
        else {
            return Err(ProcessError::invalid_state());
        };
        left_stage.process(amount, left);
        right_stage
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?
            .process(amount, right);
        Ok(())
    }

    fn apply_wavefold_voice(
        &mut self,
        index: usize,
        amount: ValueSpan,
        output: &mut [f32],
    ) -> Result<(), ProcessError> {
        let wavefolder = self
            .wavefolder
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        wavefolder.stage_mut(index)?.process(amount, output);
        Ok(())
    }

    fn apply_dc_blocker_mono(&mut self, output: &mut [f32]) -> Result<(), ProcessError> {
        let blockers = self
            .dc_blocker
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        for sample in output {
            *sample = blockers[0].process(*sample);
            if !sample.is_finite() {
                return Err(ProcessError::non_finite());
            }
        }
        Ok(())
    }

    fn apply_dc_blocker_stereo(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let blockers = self
            .dc_blocker
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        for (left, right) in left.iter_mut().zip(right.iter_mut()) {
            *left = blockers[0].process(*left);
            *right = blockers[1].process(*right);
            if !left.is_finite() || !right.is_finite() {
                return Err(ProcessError::non_finite());
            }
        }
        Ok(())
    }

    fn reset_stage_state(&mut self) {
        for component in &mut self.components {
            if let OscillatorComponentRuntime::PhaseDomain(component) = component {
                component.previous_output = 0.0;
            }
        }
        if let Some(waveshaper) = self.waveshaper.as_mut() {
            waveshaper.reset();
        }
        if let Some(wavefolder) = self.wavefolder.as_mut() {
            wavefolder.reset();
        }
        if let Some(blockers) = self.dc_blocker.as_mut() {
            for blocker in blockers {
                blocker.reset();
            }
        }
    }

    pub(super) fn reset(&mut self) -> Result<(), ProcessError> {
        let base = self.phase;
        self.restart_phases(|_| base)
    }

    fn restart_phases(&mut self, base_phase: impl Fn(usize) -> f32) -> Result<(), ProcessError> {
        for (index, component) in self.components.iter_mut().enumerate() {
            let phase = initial_phase(base_phase(index), self.unison.phase_distribution[index]);
            match component {
                OscillatorComponentRuntime::Basic(oscillator) => oscillator
                    .reset_phase(phase)
                    .map_err(ProcessError::from_dsp_error)?,
                OscillatorComponentRuntime::HardSync(oscillator) => {
                    oscillator
                        .reset_phase(phase)
                        .map_err(ProcessError::from_dsp_error)?;
                }
                OscillatorComponentRuntime::PhaseDomain(component) => {
                    component.phase = phase;
                    component.previous_output = 0.0;
                }
            }
        }
        self.reset_stage_state();
        Ok(())
    }
}

fn component_frequency(
    base_start: f32,
    base_end: f32,
    distribution: f32,
    detune: ValueSpan,
    sample_rate: f64,
    backend: CompiledOscillatorBackend,
) -> Result<(f32, f32), ProcessError> {
    let start = base_start * cents_ratio(distribution * detune.start)?;
    let end = base_end * cents_ratio(distribution * detune.end)?;
    if !start.is_finite() || !end.is_finite() || start <= 0.0 || end <= 0.0 {
        return Err(ProcessError::InvalidFrequency);
    }
    let max_frequency = backend.effective_max_frequency(sample_rate);
    Ok((start.min(max_frequency), end.min(max_frequency)))
}

fn cents_ratio(cents: f32) -> Result<f32, ProcessError> {
    if !cents.is_finite() {
        return Err(ProcessError::non_finite());
    }
    let ratio = 2.0_f32.powf(cents / 1200.0);
    if ratio.is_finite() && ratio > 0.0 {
        Ok(ratio)
    } else {
        Err(ProcessError::InvalidFrequency)
    }
}

fn clamp_frequency(
    frequency: f32,
    sample_rate: f64,
    backend: CompiledOscillatorBackend,
) -> Result<f32, ProcessError> {
    if !frequency.is_finite() || frequency <= 0.0 {
        return Err(ProcessError::InvalidFrequency);
    }
    let max_frequency = backend.effective_max_frequency(sample_rate);
    Ok(frequency.clamp(f32::MIN_POSITIVE, max_frequency))
}

fn phase_distortion_phase(phase: f32, amount: f32) -> f32 {
    if same_value(amount, 0.0) {
        return phase;
    }
    let breakpoint = 0.5 - amount * 0.45;
    if phase < breakpoint {
        0.5 * phase / breakpoint
    } else {
        0.5 + 0.5 * (phase - breakpoint) / (1.0 - breakpoint)
    }
}

impl WavefolderRuntime {
    fn new(voices: usize, scope: NonlinearScopeDefinition) -> Self {
        match scope {
            NonlinearScopeDefinition::PostMix => Self::PostMix {
                left: WavefolderStage::new(),
                right: (voices > 1).then(WavefolderStage::new),
            },
            NonlinearScopeDefinition::PerVoice => {
                Self::PerVoice((0..voices).map(|_| WavefolderStage::new()).collect())
            }
        }
    }

    fn stage_mut(&mut self, index: usize) -> Result<&mut WavefolderStage, ProcessError> {
        match self {
            Self::PostMix { left, .. } if index == 0 => Ok(left),
            Self::PerVoice(stages) => stages
                .get_mut(index)
                .ok_or_else(ProcessError::invalid_state),
            Self::PostMix { .. } => Err(ProcessError::invalid_state()),
        }
    }

    fn reset(&mut self) {
        match self {
            Self::PostMix { left, right } => {
                left.reset();
                if let Some(right) = right {
                    right.reset();
                }
            }
            Self::PerVoice(stages) => {
                for stage in stages {
                    stage.reset();
                }
            }
        }
    }
}

impl WavefolderStage {
    fn new() -> Self {
        Self {
            adaa: Adaa2State::default(),
            oversampler: Box::new(MonoOversampler::new(OversamplingFactor::X2)),
        }
    }

    fn process(&mut self, amount: ValueSpan, buffer: &mut [f32]) {
        let frames = buffer.len();
        let factor = self.oversampler.factor().multiplier();
        let Self { adaa, oversampler } = self;
        let sine = SinWavefolder;
        oversampler.process_in_place(buffer, |samples, offset| {
            for (index, sample) in samples.iter_mut().enumerate() {
                let frame = offset + index / factor;
                let amount = amount.value_at(frame, frames);
                let folded = adaa.process(&sine, (1.0 + 4.0 * amount) * *sample);
                *sample += (folded - *sample) * amount;
            }
        });
    }

    fn reset(&mut self) {
        self.adaa.reset();
        self.oversampler.reset();
    }
}

impl WaveshaperRuntime {
    fn new(sample_rate: f64, voices: usize, scope: NonlinearScopeDefinition) -> Self {
        match scope {
            NonlinearScopeDefinition::PostMix => Self::PostMix {
                left: WaveshaperStage::new(sample_rate),
                right: (voices > 1).then(|| WaveshaperStage::new(sample_rate)),
            },
            NonlinearScopeDefinition::PerVoice => Self::PerVoice(
                (0..voices)
                    .map(|_| WaveshaperStage::new(sample_rate))
                    .collect(),
            ),
        }
    }

    fn stage_mut(&mut self, index: usize) -> Result<&mut WaveshaperStage, ProcessError> {
        match self {
            Self::PostMix { left, .. } if index == 0 => Ok(left),
            Self::PerVoice(stages) => stages
                .get_mut(index)
                .ok_or_else(ProcessError::invalid_state),
            Self::PostMix { .. } => Err(ProcessError::invalid_state()),
        }
    }

    fn reset(&mut self) {
        match self {
            Self::PostMix { left, right } => {
                left.reset();
                if let Some(right) = right {
                    right.reset();
                }
            }
            Self::PerVoice(stages) => {
                for stage in stages {
                    stage.reset();
                }
            }
        }
    }
}

impl WaveshaperStage {
    fn new(sample_rate: f64) -> Self {
        Self {
            adaa: Adaa1State::default(),
            dc_blocker: DcBlocker::new(sample_rate, 10.0),
        }
    }

    fn process(&mut self, amount: ValueSpan, buffer: &mut [f32]) -> Result<(), ProcessError> {
        let frames = buffer.len();
        let tanh = TanhShaper;
        for (index, sample) in buffer.iter_mut().enumerate() {
            if !sample.is_finite() {
                return Err(ProcessError::non_finite());
            }
            let amount = amount.value_at(index, frames);
            let shape = 1.0 + amount * 3.0;
            let wet = self.adaa.process(&tanh, shape * *sample) / shape.tanh();
            let shaped = *sample + (wet - *sample) * amount;
            if !shaped.is_finite() {
                return Err(ProcessError::non_finite());
            }
            *sample = self.dc_blocker.process(shaped);
            if !sample.is_finite() {
                return Err(ProcessError::non_finite());
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.adaa.reset();
        self.dc_blocker.reset();
    }
}

fn native_waveform(waveform: OscillatorWaveform) -> DspOscillatorWaveform {
    match waveform {
        OscillatorWaveform::Sine => DspOscillatorWaveform::Sine,
        OscillatorWaveform::Saw => DspOscillatorWaveform::Saw,
        OscillatorWaveform::Square => DspOscillatorWaveform::Square,
        OscillatorWaveform::Triangle => DspOscillatorWaveform::Triangle,
        OscillatorWaveform::Pulse { .. } => DspOscillatorWaveform::Pulse,
    }
}

fn same_value(left: f32, right: f32) -> bool {
    left.total_cmp(&right).is_eq()
}

#[cfg(test)]
mod tests {
    use super::{WavefolderStage, WaveshaperStage, phase_distortion_phase};
    use crate::runtime::modulation::ValueSpan;

    const SAMPLE_RATE: f32 = 48_000.0;

    fn sine(frequency_hz: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * f64::from(frequency_hz) * index as f64
                    / f64::from(SAMPLE_RATE);
                #[allow(clippy::cast_possible_truncation)]
                {
                    0.6 * phase.sin() as f32
                }
            })
            .collect()
    }

    fn amplitudes_at(samples: &[f32], frequencies: &[f32]) -> Vec<f64> {
        frequencies
            .iter()
            .map(|frequency| {
                let mut real = 0.0_f64;
                let mut imaginary = 0.0_f64;
                for (index, sample) in samples.iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let phase = std::f64::consts::TAU * f64::from(*frequency) * index as f64
                        / f64::from(SAMPLE_RATE);
                    real += f64::from(*sample) * phase.cos();
                    imaginary -= f64::from(*sample) * phase.sin();
                }
                #[allow(clippy::cast_precision_loss)]
                let scale = 2.0 / samples.len() as f64;
                scale * real.hypot(imaginary)
            })
            .collect()
    }

    #[test]
    fn wavefolder_is_block_size_independent_and_deterministic() {
        let input = sine(3_000.0, 256);
        let amount = ValueSpan::linear(0.2, 0.9);
        let mut whole_stage = WavefolderStage::new();
        let mut whole = input.clone();
        whole_stage.process(amount, &mut whole);

        let mut split_stage = WavefolderStage::new();
        let mut split = input.clone();
        split_stage.process(ValueSpan::linear(0.2, 0.2875), &mut split[..32]);
        split_stage.process(ValueSpan::linear(0.2875, 0.4625), &mut split[32..96]);
        split_stage.process(ValueSpan::linear(0.4625, 0.9), &mut split[96..]);
        assert!(
            whole
                .iter()
                .zip(&split)
                .all(|(expected, actual)| (expected - actual).abs() < 1.0e-5)
        );

        whole_stage.reset();
        let mut repeated = input;
        whole_stage.process(amount, &mut repeated);
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(expected, actual)| expected.to_bits() == actual.to_bits())
        );
    }

    #[test]
    fn waveshaper_is_block_size_independent_and_deterministic() {
        let input = sine(2_000.0, 256);
        let amount = ValueSpan::linear(0.1, 0.8);
        let mut whole_stage = WaveshaperStage::new(48_000.0);
        let mut whole = input.clone();
        whole_stage
            .process(amount, &mut whole)
            .expect("whole block processes");

        let mut split_stage = WaveshaperStage::new(48_000.0);
        let mut split = input.clone();
        split_stage
            .process(ValueSpan::linear(0.1, 0.275), &mut split[..64])
            .expect("first split block processes");
        split_stage
            .process(ValueSpan::linear(0.275, 0.8), &mut split[64..])
            .expect("second split block processes");
        assert!(
            whole
                .iter()
                .zip(&split)
                .all(|(expected, actual)| (expected - actual).abs() < 1.0e-5)
        );

        whole_stage.reset();
        let mut repeated = input;
        whole_stage
            .process(amount, &mut repeated)
            .expect("reset block processes");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(expected, actual)| expected.to_bits() == actual.to_bits())
        );
    }

    #[test]
    fn wavefolder_suppresses_folding_aliases() {
        let input = sine(11_000.0, 16_384);
        let lead_in = 4_096;
        let naive: Vec<f32> = input.iter().map(|sample| (5.0 * sample).sin()).collect();
        let mut stage = WavefolderStage::new();
        let mut folded = input;
        stage.process(ValueSpan::linear(1.0, 1.0), &mut folded);

        let alias_frequencies = [7_000.0_f32, 15_000.0];
        let naive_alias = amplitudes_at(&naive[lead_in..], &alias_frequencies);
        let folded_alias = amplitudes_at(&folded[lead_in..], &alias_frequencies);
        for (naive, folded) in naive_alias.iter().zip(&folded_alias) {
            assert!(folded < &(naive * 0.01), "naive {naive}, folded {folded}");
        }
    }

    fn max_absolute_difference(left: &[f32], right: &[f32]) -> f32 {
        left.iter()
            .zip(right)
            .map(|(left, right)| (left - right).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn wavefolder_state_is_continuous_when_amount_leaves_zero() {
        let input = sine(441.0, 256);
        let boundary = 33;
        let mut zero_stage = WavefolderStage::new();
        let mut reference_stage = WavefolderStage::new();
        let mut zero = input.clone();
        let mut reference = input;
        zero_stage.process(ValueSpan::linear(0.0, 0.0), &mut zero[..boundary]);
        reference_stage.process(
            ValueSpan::linear(1.0e-6, 1.0e-6),
            &mut reference[..boundary],
        );
        zero_stage.process(ValueSpan::linear(0.0, 0.8), &mut zero[boundary..]);
        reference_stage.process(ValueSpan::linear(0.0, 0.8), &mut reference[boundary..]);
        let difference = max_absolute_difference(&zero, &reference);
        assert!(
            difference < 1.0e-4,
            "amount leaving zero changed the state: {difference}"
        );
    }

    #[test]
    fn waveshaper_state_is_continuous_when_amount_leaves_zero() {
        let input = sine(441.0, 256);
        let boundary = 33;
        let mut zero_stage = WaveshaperStage::new(48_000.0);
        let mut reference_stage = WaveshaperStage::new(48_000.0);
        let mut zero = input.clone();
        let mut reference = input;
        zero_stage
            .process(ValueSpan::linear(0.0, 0.0), &mut zero[..boundary])
            .expect("zero amount processes");
        reference_stage
            .process(
                ValueSpan::linear(1.0e-6, 1.0e-6),
                &mut reference[..boundary],
            )
            .expect("small amount processes");
        zero_stage
            .process(ValueSpan::linear(0.0, 0.8), &mut zero[boundary..])
            .expect("zero amount ramp processes");
        reference_stage
            .process(ValueSpan::linear(0.0, 0.8), &mut reference[boundary..])
            .expect("reference amount ramp processes");
        let difference = max_absolute_difference(&zero, &reference);
        assert!(
            difference < 1.0e-4,
            "amount leaving zero changed the state: {difference}"
        );
    }

    #[test]
    fn phase_distortion_amount_zero_is_identity() {
        for phase in [0.0, 0.1, 0.49, 0.5, 0.9, 0.999] {
            assert_eq!(
                phase_distortion_phase(phase, 0.0).to_bits(),
                phase.to_bits()
            );
        }
    }

    #[test]
    fn phase_distortion_mapping_is_continuous_at_the_breakpoint() {
        let amount = 0.75;
        let breakpoint = 0.5 - amount * 0.45;
        let left = phase_distortion_phase(breakpoint - 1.0e-6, amount);
        let right = phase_distortion_phase(breakpoint + 1.0e-6, amount);
        assert!((left - right).abs() < 1.0e-5);
        assert!((phase_distortion_phase(0.0, amount) - 0.0).abs() < f32::EPSILON);
        assert!((phase_distortion_phase(0.999_999, amount) - 1.0).abs() < 1.0e-5);
    }
}
