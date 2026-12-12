use std::sync::Arc;

use crate::compiler::{CompiledOperatorModulation, CompiledOperatorTopology, CompiledUnison};
use crate::definition::{
    OPERATOR_AM_RING_AMOUNT_MAX, OPERATOR_AM_RING_AMOUNT_MIN, OPERATOR_FEEDBACK_MAX,
    OPERATOR_FEEDBACK_MIN, OPERATOR_LEVEL_MAX, OPERATOR_LEVEL_MIN,
    OPERATOR_PHASE_FREQUENCY_AMOUNT_MAX, OPERATOR_PHASE_FREQUENCY_AMOUNT_MIN, OPERATOR_RATIO_MAX,
    OPERATOR_RATIO_MIN, OperatorModulationMode, PhaseMode,
};
use crate::parameter::generator::{UNISON_DETUNE, UNISON_SPREAD};
use crate::process::{NoteId, ProcessError, ProcessSpec};

use super::super::adsr::AdsrRuntime;
use super::super::dsp::{MonoOversampler, OversamplingFactor};
use super::super::mix::{constant_power_pan, mix_component_sample};
use super::super::modulation::{LayerGeneratorTargetSpan, OperatorTargetSpan, ValueSpan};
use super::{
    base_frequencies, deterministic_phase, ensure_finite, initial_phase, validate_generator_span,
};

const MAX_OPERATORS: usize = 4;

struct OperatorComponentRuntime {
    phases: [f64; MAX_OPERATORS],
    previous_output_1: [f32; MAX_OPERATORS],
    previous_output_2: [f32; MAX_OPERATORS],
    oversampler: MonoOversampler,
    previous_frame: Option<OperatorFrameParameters>,
}

#[derive(Debug, Clone, Copy, Default)]
struct OperatorFrameParameters {
    base_frequency: f32,
    ratio: [f32; MAX_OPERATORS],
    detune_cents: [f32; MAX_OPERATORS],
    modulation_amount: [f32; MAX_OPERATORS],
    feedback: [f32; MAX_OPERATORS],
    level: [f32; MAX_OPERATORS],
    envelope: [f32; MAX_OPERATORS],
}

impl OperatorFrameParameters {
    fn interpolate(previous: &Self, current: &Self, position: f32) -> Self {
        let mix = |start: f32, end: f32| start + (end - start) * position;
        Self {
            base_frequency: mix(previous.base_frequency, current.base_frequency),
            ratio: std::array::from_fn(|index| mix(previous.ratio[index], current.ratio[index])),
            detune_cents: std::array::from_fn(|index| {
                mix(previous.detune_cents[index], current.detune_cents[index])
            }),
            modulation_amount: std::array::from_fn(|index| {
                mix(
                    previous.modulation_amount[index],
                    current.modulation_amount[index],
                )
            }),
            feedback: std::array::from_fn(|index| {
                mix(previous.feedback[index], current.feedback[index])
            }),
            level: std::array::from_fn(|index| mix(previous.level[index], current.level[index])),
            envelope: std::array::from_fn(|index| {
                mix(previous.envelope[index], current.envelope[index])
            }),
        }
    }
}

pub(crate) struct OperatorModulationRuntime {
    components: Vec<OperatorComponentRuntime>,
    envelopes: [AdsrRuntime; 4],
    initial_phases: [f32; 4],
    mode: OperatorModulationMode,
    topology: CompiledOperatorTopology,
    phase_mode: PhaseMode,
    unison: Arc<CompiledUnison>,
    max_frequency: f32,
}

impl OperatorModulationRuntime {
    pub(super) fn new(
        compiled: &CompiledOperatorModulation,
        _spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let voices = compiled.unison.detune_distribution.len();
        if !(1..=4).contains(&voices)
            || compiled.unison.phase_distribution.len() != voices
            || !compiled.effective_max_frequency.is_finite()
            || compiled.effective_max_frequency <= 0.0
        {
            return Err(ProcessError::invalid_state());
        }
        let oversampling = OversamplingFactor::from(compiled.oversampling);
        let initial_phases = std::array::from_fn(|index| compiled.operators[index].phase);
        let mut components = Vec::with_capacity(voices);
        for offset in compiled.unison.phase_distribution.iter().copied() {
            components.push(OperatorComponentRuntime {
                phases: std::array::from_fn(|index| {
                    f64::from(initial_phase(initial_phases[index], offset))
                }),
                previous_output_1: [0.0; MAX_OPERATORS],
                previous_output_2: [0.0; MAX_OPERATORS],
                oversampler: MonoOversampler::new(oversampling),
                previous_frame: None,
            });
        }
        let envelopes =
            std::array::from_fn(|index| AdsrRuntime::new(compiled.operators[index].envelope));
        Ok(Self {
            components,
            envelopes,
            initial_phases,
            mode: compiled.mode,
            topology: compiled.topology,
            phase_mode: compiled.phase_mode,
            unison: Arc::clone(&compiled.unison),
            max_frequency: compiled.effective_max_frequency,
        })
    }

    pub(super) fn start(&mut self, note_id: NoteId, layer_index: usize) {
        match self.phase_mode {
            PhaseMode::Reset => self.reset_phases(|_, _| None),
            PhaseMode::FreeRun => {}
            PhaseMode::RandomDeterministic => self.reset_phases(|component, operator| {
                Some(deterministic_phase(
                    note_id,
                    layer_index,
                    component * MAX_OPERATORS + operator,
                ))
            }),
        }
        for component in &mut self.components {
            component.previous_output_1 = [0.0; MAX_OPERATORS];
            component.previous_output_2 = [0.0; MAX_OPERATORS];
            component.previous_frame = None;
            component.oversampler.reset();
        }
        for envelope in &mut self.envelopes {
            envelope.note_on();
        }
    }

    pub(super) fn note_off(&mut self) {
        for envelope in &mut self.envelopes {
            envelope.note_off();
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
        let LayerGeneratorTargetSpan::OperatorModulation {
            operators,
            unison_detune,
            unison_spread,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        if mono.len() < frames
            || left.len() < frames
            || right.len() < frames
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
        {
            return Err(ProcessError::invalid_state());
        }
        validate_targets(operators, self.mode)?;
        let detune = unison_detune.unwrap_or(ValueSpan::linear(0.0, 0.0));
        let spread = unison_spread.unwrap_or(ValueSpan::linear(0.0, 0.0));
        validate_generator_span(&detune, UNISON_DETUNE)?;
        validate_generator_span(&spread, UNISON_SPREAD)?;
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        let topology = self.topology;
        let mode = self.mode;
        let normalization = self.unison.normalization;
        let max_frequency = self.max_frequency;
        let distribution = self.unison.detune_distribution.as_ref();

        if self.components.len() == 1 {
            for (frame, output) in mono.iter_mut().take(frames).enumerate() {
                let envelopes = std::array::from_fn(|index| self.envelopes[index].next_sample());
                let parameters = frame_parameters(
                    frame,
                    frames,
                    base_start,
                    base_end,
                    distribution[0],
                    detune,
                    operators,
                    envelopes,
                );
                let component = self
                    .components
                    .first_mut()
                    .ok_or_else(ProcessError::invalid_state)?;
                *output = render_frame(
                    component,
                    &parameters,
                    mode,
                    topology,
                    sample_rate,
                    max_frequency,
                )?;
            }
            return ensure_finite(&mono[..frames]);
        }

        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        for frame in 0..frames {
            let envelopes = std::array::from_fn(|index| self.envelopes[index].next_sample());
            let current_spread = spread.value_at(frame, frames);
            for (component_index, component) in self.components.iter_mut().enumerate() {
                let component_distribution = *distribution
                    .get(component_index)
                    .ok_or_else(ProcessError::invalid_state)?;
                let parameters = frame_parameters(
                    frame,
                    frames,
                    base_start,
                    base_end,
                    component_distribution,
                    detune,
                    operators,
                    envelopes,
                );
                let sample = render_frame(
                    component,
                    &parameters,
                    mode,
                    topology,
                    sample_rate,
                    max_frequency,
                )?;
                let pan = *self
                    .unison
                    .pan_distribution
                    .get(component_index)
                    .ok_or_else(ProcessError::invalid_state)?;
                let (left_gain, right_gain) = constant_power_pan(pan * current_spread);
                if !mix_component_sample(
                    frame,
                    frames,
                    sample,
                    &mut left[..frames],
                    &mut right[..frames],
                    ValueSpan::linear(left_gain, left_gain),
                    ValueSpan::linear(right_gain, right_gain),
                    normalization,
                ) {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])
    }

    pub(super) fn reset(&mut self) {
        self.reset_phases(|_, _| None);
        for component in &mut self.components {
            component.previous_output_1 = [0.0; MAX_OPERATORS];
            component.previous_output_2 = [0.0; MAX_OPERATORS];
            component.previous_frame = None;
            component.oversampler.reset();
        }
        for envelope in &mut self.envelopes {
            envelope.reset();
        }
    }

    fn reset_phases(&mut self, random_base: impl Fn(usize, usize) -> Option<f32>) {
        let initial_phases = self.initial_phases;
        for (component_index, (component, offset)) in self
            .components
            .iter_mut()
            .zip(self.unison.phase_distribution.iter().copied())
            .enumerate()
        {
            component.phases = std::array::from_fn(|index| {
                let base = random_base(component_index, index).unwrap_or(initial_phases[index]);
                f64::from(initial_phase(base, offset))
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn frame_parameters(
    frame: usize,
    frames: usize,
    base_start: f32,
    base_end: f32,
    distribution: f32,
    unison_detune: ValueSpan,
    targets: &[OperatorTargetSpan; 4],
    envelope: [f32; 4],
) -> OperatorFrameParameters {
    let unison_detune_cents = distribution * unison_detune.value_at(frame, frames);
    let mut parameters = OperatorFrameParameters {
        base_frequency: ValueSpan::linear(base_start, base_end).value_at(frame, frames),
        envelope,
        ..OperatorFrameParameters::default()
    };
    for (index, target) in targets.iter().enumerate() {
        parameters.ratio[index] = target.ratio.value_at(frame, frames);
        parameters.detune_cents[index] =
            target.detune.value_at(frame, frames) + unison_detune_cents;
        parameters.modulation_amount[index] = target
            .modulation_amount
            .map_or(0.0, |amount| amount.value_at(frame, frames));
        parameters.feedback[index] = target
            .feedback
            .map_or(0.0, |amount| amount.value_at(frame, frames));
        parameters.level[index] = target
            .level
            .map_or(0.0, |level| level.value_at(frame, frames));
    }
    parameters
}

fn render_frame(
    component: &mut OperatorComponentRuntime,
    parameters: &OperatorFrameParameters,
    mode: OperatorModulationMode,
    topology: CompiledOperatorTopology,
    sample_rate: f64,
    max_frequency: f32,
) -> Result<f32, ProcessError> {
    let factor = component.oversampler.factor().multiplier();
    #[allow(clippy::cast_precision_loss)]
    let os_sample_rate = sample_rate * factor as f64;
    let mut oversampled = [0.0_f32; 4];
    let previous = component.previous_frame;
    for (index, sample) in oversampled.iter_mut().take(factor).enumerate() {
        let interpolated = match previous {
            Some(previous) => {
                #[allow(clippy::cast_precision_loss)]
                let position = (index + 1) as f32 / factor as f32;
                OperatorFrameParameters::interpolate(&previous, parameters, position)
            }
            None => *parameters,
        };
        *sample = component.render_os_sample(
            &interpolated,
            mode,
            topology,
            os_sample_rate,
            max_frequency,
        )?;
    }
    component.previous_frame = Some(*parameters);
    let mut output = [0.0_f32; 1];
    component
        .oversampler
        .downsample_block_from_os(&oversampled[..factor], &mut output);
    Ok(output[0])
}

impl OperatorComponentRuntime {
    #[allow(clippy::too_many_lines)]
    fn render_os_sample(
        &mut self,
        parameters: &OperatorFrameParameters,
        mode: OperatorModulationMode,
        topology: CompiledOperatorTopology,
        os_sample_rate: f64,
        max_frequency: f32,
    ) -> Result<f32, ProcessError> {
        let mut current_outputs = [0.0_f32; MAX_OPERATORS];
        for operator_index in topology.evaluation_order {
            let index = usize::from(operator_index);
            let frequency = operator_frequency(
                parameters.base_frequency,
                parameters.ratio[index],
                parameters.detune_cents[index],
                max_frequency,
            )?;
            let incoming = topology.incoming_masks[index];
            let feedback = parameters.feedback[index]
                * 0.5
                * (self.previous_output_1[index] + self.previous_output_2[index]);
            let signal = match mode {
                OperatorModulationMode::Phase => {
                    let modulation = incoming_modulation(
                        topology.evaluation_order,
                        incoming,
                        &parameters.modulation_amount,
                        &current_outputs,
                    )?;
                    let read_phase = self.phases[index] + f64::from(modulation * 0.5 + feedback);
                    let signal = sine_value(read_phase, parameters.envelope[index]);
                    self.advance_phase(index, frequency, os_sample_rate)?;
                    signal
                }
                OperatorModulationMode::Frequency => {
                    let modulation = incoming_modulation(
                        topology.evaluation_order,
                        incoming,
                        &parameters.modulation_amount,
                        &current_outputs,
                    )?;
                    let instantaneous = frequency * (1.0 + modulation + feedback);
                    let instantaneous = clamp_frequency(instantaneous, max_frequency)?;
                    let signal = sine_value(self.phases[index], parameters.envelope[index]);
                    self.advance_phase(index, instantaneous, os_sample_rate)?;
                    signal
                }
                OperatorModulationMode::Amplitude => {
                    let mut multiplier = 1.0;
                    for operator_index in topology.evaluation_order {
                        let modulator = usize::from(operator_index);
                        if incoming & (1_u8 << modulator) != 0 {
                            multiplier *= 1.0
                                + current_outputs[modulator]
                                    * parameters.modulation_amount[modulator];
                        }
                    }
                    if !multiplier.is_finite() {
                        return Err(ProcessError::non_finite());
                    }
                    let signal = sine_value(self.phases[index], parameters.envelope[index])
                        * multiplier.clamp(0.0, 4.0);
                    self.advance_phase(index, frequency, os_sample_rate)?;
                    signal
                }
                OperatorModulationMode::Ring => {
                    let mut signal = sine_value(self.phases[index], parameters.envelope[index]);
                    for operator_index in topology.evaluation_order {
                        let modulator = usize::from(operator_index);
                        if incoming & (1_u8 << modulator) != 0 {
                            let amount = parameters.modulation_amount[modulator];
                            let product = signal * current_outputs[modulator];
                            signal += (product - signal) * amount;
                        }
                    }
                    self.advance_phase(index, frequency, os_sample_rate)?;
                    signal
                }
            };
            if !signal.is_finite() {
                return Err(ProcessError::non_finite());
            }
            current_outputs[index] = signal;
        }

        let mut carrier_sum = 0.0;
        for (index, output) in current_outputs.iter().enumerate() {
            if topology.carrier_mask & (1_u8 << index) != 0 {
                carrier_sum += output * parameters.level[index];
            }
        }
        for (index, output) in current_outputs.iter().enumerate() {
            self.previous_output_2[index] = self.previous_output_1[index];
            self.previous_output_1[index] = *output;
        }
        let output = carrier_sum * topology.carrier_normalization;
        if output.is_finite() {
            Ok(output)
        } else {
            Err(ProcessError::non_finite())
        }
    }

    fn advance_phase(
        &mut self,
        index: usize,
        frequency: f32,
        os_sample_rate: f64,
    ) -> Result<(), ProcessError> {
        if !frequency.is_finite() || !os_sample_rate.is_finite() || os_sample_rate <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        self.phases[index] =
            (self.phases[index] + f64::from(frequency) / os_sample_rate).rem_euclid(1.0);
        if self.phases[index].is_finite() {
            Ok(())
        } else {
            Err(ProcessError::non_finite())
        }
    }
}

#[inline]
fn sine_value(phase: f64, envelope: f32) -> f32 {
    let value = (std::f64::consts::TAU * phase).sin() * f64::from(envelope);
    #[allow(clippy::cast_possible_truncation)]
    {
        value as f32
    }
}

#[inline]
fn incoming_modulation(
    evaluation_order: [u8; 4],
    incoming: u8,
    amounts: &[f32; MAX_OPERATORS],
    current_outputs: &[f32; MAX_OPERATORS],
) -> Result<f32, ProcessError> {
    let mut modulation = 0.0_f32;
    for operator_index in evaluation_order {
        let modulator = usize::from(operator_index);
        if incoming & (1_u8 << modulator) != 0 {
            modulation += current_outputs[modulator] * amounts[modulator];
        }
    }
    if modulation.is_finite() {
        Ok(modulation)
    } else {
        Err(ProcessError::non_finite())
    }
}

fn validate_targets(
    targets: &[OperatorTargetSpan; 4],
    mode: OperatorModulationMode,
) -> Result<(), ProcessError> {
    for target in targets {
        validate_span(target.ratio, OPERATOR_RATIO_MIN, OPERATOR_RATIO_MAX)?;
        validate_span(target.detune, f32::MIN, f32::MAX)?;
        if let Some(level) = target.level {
            validate_span(level, OPERATOR_LEVEL_MIN, OPERATOR_LEVEL_MAX)?;
        }
        if let Some(amount) = target.modulation_amount {
            let (min, max) = match mode {
                OperatorModulationMode::Phase | OperatorModulationMode::Frequency => (
                    OPERATOR_PHASE_FREQUENCY_AMOUNT_MIN,
                    OPERATOR_PHASE_FREQUENCY_AMOUNT_MAX,
                ),
                OperatorModulationMode::Amplitude | OperatorModulationMode::Ring => {
                    (OPERATOR_AM_RING_AMOUNT_MIN, OPERATOR_AM_RING_AMOUNT_MAX)
                }
            };
            validate_span(amount, min, max)?;
        }
        if let Some(feedback) = target.feedback {
            validate_span(feedback, OPERATOR_FEEDBACK_MIN, OPERATOR_FEEDBACK_MAX)?;
        }
    }
    Ok(())
}

fn validate_span(span: ValueSpan, min: f32, max: f32) -> Result<(), ProcessError> {
    if span.start.is_finite()
        && span.end.is_finite()
        && (min..=max).contains(&span.start)
        && (min..=max).contains(&span.end)
    {
        Ok(())
    } else {
        Err(ProcessError::invalid_input())
    }
}

fn operator_frequency(
    base_frequency: f32,
    ratio: f32,
    detune_cents: f32,
    max_frequency: f32,
) -> Result<f32, ProcessError> {
    if !base_frequency.is_finite()
        || !ratio.is_finite()
        || ratio <= 0.0
        || !detune_cents.is_finite()
        || !max_frequency.is_finite()
        || max_frequency <= 0.0
    {
        return Err(ProcessError::InvalidFrequency);
    }
    let detune_ratio = crate::compiler::cents_to_ratio(detune_cents);
    let frequency = base_frequency * ratio * detune_ratio;
    if !frequency.is_finite() || frequency <= 0.0 {
        return Err(ProcessError::InvalidFrequency);
    }
    Ok(frequency.min(max_frequency))
}

fn clamp_frequency(frequency: f32, max_frequency: f32) -> Result<f32, ProcessError> {
    if !frequency.is_finite() || !max_frequency.is_finite() || max_frequency <= 0.0 {
        return Err(ProcessError::InvalidFrequency);
    }
    Ok(frequency.clamp(-max_frequency, max_frequency))
}

#[cfg(test)]
mod tests {
    use super::operator_frequency;

    #[test]
    fn operator_frequency_applies_ratio_and_detune_before_clamping() {
        let frequency =
            operator_frequency(440.0, 2.0, 1_200.0, 10_000.0).expect("valid operator frequency");
        assert!((frequency - 1_760.0).abs() < 1.0e-4);

        let clamped = operator_frequency(440.0, 32.0, 0.0, 5_000.0)
            .expect("valid clamped operator frequency");
        assert!((clamped - 5_000.0).abs() < 1.0e-4);
    }
}
