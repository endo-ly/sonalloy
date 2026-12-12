use crate::compiler::CompiledPhysicalString;
use crate::parameter::generator::{
    PHYSICAL_STRING_BODY_RESONANCE, PHYSICAL_STRING_BRIGHTNESS, PHYSICAL_STRING_COUPLING,
    PHYSICAL_STRING_DECAY_SECONDS, PHYSICAL_STRING_STIFFNESS,
};
use crate::process::{NoteId, ProcessError, ProcessSpec};

use super::super::dsp::{DcBlocker, SvfCoefficients, SvfFilter, SvfMode, db_to_linear};
use super::super::fractional_delay::{
    DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader, thiran1_phase_delay,
};
use super::super::modulation::{LayerGeneratorTargetSpan, ValueSpan};
use super::physical_exciter::{
    MIN_PHYSICAL_FREQUENCY_HZ, PhysicalExciterRuntime, pick_delay_frames, valid_physical_frequency,
};
use super::{base_frequencies, ensure_finite, validate_generator_span};

const LOOP_DC_BLOCK_HZ: f64 = 5.0;
const DISPERSION_STAGES: usize = 4;
const DAMPING_SCALE: f32 = 0.92;
const DISPERSION_SCALE: f32 = -0.65;
const COUPLING_SCALE: f32 = 0.015;
const SECOND_POLARIZATION_CENTS: f32 = 1.8;
const SECOND_POLARIZATION_DECAY_SCALE: f32 = 1.08;
const FIRST_POLARIZATION_GAIN: f32 = 0.85;
const SECOND_POLARIZATION_GAIN: f32 = 0.52;
const DIRECT_GAIN: f32 = 0.82;
const CROSS_GAIN: f32 = 0.18;
const BODY_LEVEL_COMPENSATION: f32 = 0.78;
const MINIMUM_DELAY_FRAMES: f32 = 1.5;
const MAX_FEEDBACK: f32 = 0.9999;

const BODY_BANDS: [(f32, f32, f32); 3] = [(110.0, 4.0, 4.5), (240.0, 5.0, 3.5), (480.0, 6.0, 2.5)];

#[derive(Clone, Copy)]
struct PhysicalStringCoefficients {
    delay_frames: f32,
    feedback: f32,
    lowpass_coefficient: f32,
    dispersion_coefficient: f32,
}

#[derive(Clone, Copy)]
struct PhysicalStringParameterSpans {
    base: ValueSpan,
    decay_seconds: ValueSpan,
    brightness: ValueSpan,
    stiffness: ValueSpan,
    coupling: ValueSpan,
    body_resonance: ValueSpan,
}

struct Polarization {
    delay: FractionalDelayLine,
    reader: FractionalDelayReader,
    lowpass_state: f32,
    dispersion_input: [f32; DISPERSION_STAGES],
    dispersion_output: [f32; DISPERSION_STAGES],
    dc_blocker: DcBlocker,
    excitation_gain: f32,
}

impl Polarization {
    fn new(max_delay_frames: usize, sample_rate: f64, gain: f32) -> Self {
        Self {
            delay: FractionalDelayLine::new(max_delay_frames),
            reader: FractionalDelayReader::new(DelayInterpolationMode::Thiran1),
            lowpass_state: 0.0,
            dispersion_input: [0.0; DISPERSION_STAGES],
            dispersion_output: [0.0; DISPERSION_STAGES],
            dc_blocker: DcBlocker::new(sample_rate, LOOP_DC_BLOCK_HZ),
            excitation_gain: gain,
        }
    }

    fn reset(&mut self) {
        self.delay.reset();
        self.reader.reset();
        self.lowpass_state = 0.0;
        self.dispersion_input = [0.0; DISPERSION_STAGES];
        self.dispersion_output = [0.0; DISPERSION_STAGES];
        self.dc_blocker.reset();
    }

    fn step(
        &mut self,
        coefficients: PhysicalStringCoefficients,
        excitation: f32,
    ) -> Result<f32, ProcessError> {
        let delayed = self
            .delay
            .read_with(&mut self.reader, coefficients.delay_frames)?;
        let lowpass = coefficients.lowpass_coefficient.mul_add(
            self.lowpass_state,
            (1.0 - coefficients.lowpass_coefficient) * delayed,
        );
        self.lowpass_state = lowpass;
        let mut value = lowpass;
        for index in 0..DISPERSION_STAGES {
            let output = coefficients.dispersion_coefficient.mul_add(
                value,
                self.dispersion_input[index]
                    - coefficients.dispersion_coefficient * self.dispersion_output[index],
            );
            self.dispersion_input[index] = value;
            self.dispersion_output[index] = output;
            value = output;
        }
        let block_free = self.dc_blocker.process(value);
        self.delay
            .write(excitation.mul_add(self.excitation_gain, block_free * coefficients.feedback))?;
        Ok(block_free)
    }
}

struct BodyChannel {
    filters: [SvfFilter; BODY_BANDS.len()],
}

impl BodyChannel {
    fn new() -> Self {
        Self {
            filters: [SvfFilter::default(); BODY_BANDS.len()],
        }
    }

    fn reset(&mut self) {
        for filter in &mut self.filters {
            filter.reset();
        }
    }

    fn process(&mut self, input: f32, coefficients: &[SvfCoefficients; BODY_BANDS.len()]) -> f32 {
        let mut value = input;
        for (filter, coefficients) in self.filters.iter_mut().zip(coefficients) {
            value = filter.process_with_coeffs(value, coefficients);
        }
        value
    }
}

pub(crate) struct PhysicalStringRuntime {
    sample_rate_f32: f32,
    max_delay_frames: usize,
    effective_max_frequency: f32,
    first: Polarization,
    second: Polarization,
    body_left: BodyChannel,
    body_right: BodyChannel,
    body_coefficients: [SvfCoefficients; BODY_BANDS.len()],
    exciter: PhysicalExciterRuntime,
    exciter_scratch: Vec<f32>,
    pick_position: f32,
    note_id: NoteId,
    velocity: f32,
    excitation_started: bool,
}

impl PhysicalStringRuntime {
    pub(super) fn new(
        compiled: &CompiledPhysicalString,
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        #[allow(clippy::cast_possible_truncation)]
        let sample_rate_f32 = spec.sample_rate as f32;
        if !sample_rate_f32.is_finite()
            || sample_rate_f32 <= 0.0
            || !compiled.effective_max_frequency.is_finite()
            || compiled.effective_max_frequency <= MIN_PHYSICAL_FREQUENCY_HZ
        {
            return Err(ProcessError::invalid_state());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let max_delay_frames = ((spec.sample_rate / f64::from(MIN_PHYSICAL_FREQUENCY_HZ)).ceil()
            as usize)
            .saturating_add(4);
        let body_coefficients = BODY_BANDS.map(|(frequency, q, gain_db)| {
            SvfCoefficients::compute(spec.sample_rate, SvfMode::Peak, frequency, q, gain_db)
        });
        Ok(Self {
            sample_rate_f32,
            max_delay_frames,
            effective_max_frequency: compiled.effective_max_frequency,
            first: Polarization::new(max_delay_frames, spec.sample_rate, FIRST_POLARIZATION_GAIN),
            second: Polarization::new(max_delay_frames, spec.sample_rate, SECOND_POLARIZATION_GAIN),
            body_left: BodyChannel::new(),
            body_right: BodyChannel::new(),
            body_coefficients,
            exciter: PhysicalExciterRuntime::new(
                compiled.exciter,
                compiled.layer_hash,
                spec.sample_rate,
            )?,
            exciter_scratch: vec![0.0; spec.max_block_size],
            pick_position: compiled.pick_position,
            note_id: 0,
            velocity: 1.0,
            excitation_started: false,
        })
    }

    /// Start one note. `velocity` is normalized to the inclusive zero-to-one range by the voice.
    pub(super) fn start(&mut self, note_id: NoteId, velocity: f32) {
        self.reset();
        self.note_id = note_id;
        self.velocity = velocity;
        self.excitation_started = false;
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::too_many_arguments
    )]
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
        let LayerGeneratorTargetSpan::PhysicalString {
            decay_seconds,
            brightness,
            stiffness,
            coupling,
            body_resonance,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        let requested_sample_rate = sample_rate as f32;
        if mono.len() < frames
            || left.len() < frames
            || right.len() < frames
            || self.exciter_scratch.len() < frames
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
            || requested_sample_rate
                .total_cmp(&self.sample_rate_f32)
                .is_ne()
        {
            return Err(ProcessError::invalid_state());
        }
        validate_generator_span(decay_seconds, PHYSICAL_STRING_DECAY_SECONDS)?;
        validate_generator_span(brightness, PHYSICAL_STRING_BRIGHTNESS)?;
        validate_generator_span(stiffness, PHYSICAL_STRING_STIFFNESS)?;
        validate_generator_span(coupling, PHYSICAL_STRING_COUPLING)?;
        validate_generator_span(body_resonance, PHYSICAL_STRING_BODY_RESONANCE)?;
        let (base_start, base_end) = base_frequencies(note_number, tuning_start, tuning_end)?;
        if !valid_physical_frequency(base_start, self.effective_max_frequency)
            || !valid_physical_frequency(base_end, self.effective_max_frequency)
        {
            return Err(ProcessError::InvalidFrequency);
        }
        if !self.excitation_started {
            let pick_delay =
                pick_delay_frames(self.pick_position, self.sample_rate_f32, base_start);
            self.exciter
                .start(self.note_id, self.velocity, Some(pick_delay));
            self.excitation_started = true;
        }
        self.exciter
            .render(frames, &mut self.exciter_scratch[..frames])?;
        let spans = PhysicalStringParameterSpans {
            base: ValueSpan::linear(base_start, base_end),
            decay_seconds: *decay_seconds,
            brightness: *brightness,
            stiffness: *stiffness,
            coupling: *coupling,
            body_resonance: *body_resonance,
        };
        let cache = StringCoefficientCache::new(
            self.sample_rate_f32,
            self.max_delay_frames as f32,
            spans,
            &self.first.dc_blocker,
        )?;
        for (index, sample) in mono[..frames].iter_mut().enumerate() {
            let current = cache.value_at(
                self.sample_rate_f32,
                self.max_delay_frames as f32,
                index,
                frames,
                spans,
                &self.first.dc_blocker,
            )?;
            let excitation = self.exciter_scratch[index];
            let first = self.first.step(current.first, excitation)?;
            let second = self.second.step(current.second, excitation)?;
            let angle = COUPLING_SCALE * spans.coupling.value_at(index, frames);
            let (sin, cos) = angle.sin_cos();
            let coupled_first = first * cos - second * sin;
            let coupled_second = first * sin + second * cos;
            let dry_left = DIRECT_GAIN.mul_add(coupled_first, CROSS_GAIN * coupled_second);
            let dry_right = CROSS_GAIN.mul_add(coupled_first, DIRECT_GAIN * coupled_second);
            let body = spans.body_resonance.value_at(index, frames);
            let wet_left = self.body_left.process(dry_left, &self.body_coefficients);
            let wet_right = self.body_right.process(dry_right, &self.body_coefficients);
            let gain = 1.0 - body;
            left[index] = dry_left * gain + wet_left * body * BODY_LEVEL_COMPENSATION;
            right[index] = dry_right * gain + wet_right * body * BODY_LEVEL_COMPENSATION;
            *sample = f32::midpoint(left[index], right[index]);
            if !(*sample).is_finite() || !left[index].is_finite() || !right[index].is_finite() {
                return Err(ProcessError::non_finite());
            }
        }
        ensure_finite(&mono[..frames])?;
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])
    }

    pub(super) fn reset(&mut self) {
        self.first.reset();
        self.second.reset();
        self.body_left.reset();
        self.body_right.reset();
        self.exciter.reset();
        self.excitation_started = false;
    }
}

#[derive(Clone, Copy)]
struct StringCoefficientPair {
    first: PhysicalStringCoefficients,
    second: PhysicalStringCoefficients,
}

impl StringCoefficientPair {
    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        sample_rate: f32,
        max_delay_frames: f32,
        frequency: f32,
        decay: f32,
        brightness: f32,
        stiffness: f32,
        dc_blocker: &DcBlocker,
    ) -> Result<Self, ProcessError> {
        Ok(Self {
            first: evaluate_coefficients(
                sample_rate,
                max_delay_frames,
                frequency,
                decay,
                brightness,
                stiffness,
                dc_blocker,
            )?,
            second: evaluate_coefficients(
                sample_rate,
                max_delay_frames,
                frequency * second_ratio(),
                decay * SECOND_POLARIZATION_DECAY_SCALE,
                brightness,
                stiffness,
                dc_blocker,
            )?,
        })
    }
}

struct StringCoefficientCache {
    constant: Option<StringCoefficientPair>,
}

impl StringCoefficientCache {
    fn new(
        sample_rate: f32,
        max_delay_frames: f32,
        spans: PhysicalStringParameterSpans,
        dc_blocker: &DcBlocker,
    ) -> Result<Self, ProcessError> {
        let constant = if spans.base.is_constant()
            && spans.decay_seconds.is_constant()
            && spans.brightness.is_constant()
            && spans.stiffness.is_constant()
        {
            Some(StringCoefficientPair::evaluate(
                sample_rate,
                max_delay_frames,
                spans.base.start,
                spans.decay_seconds.start,
                spans.brightness.start,
                spans.stiffness.start,
                dc_blocker,
            )?)
        } else {
            None
        };
        Ok(Self { constant })
    }

    fn value_at(
        &self,
        sample_rate: f32,
        max_delay_frames: f32,
        index: usize,
        frames: usize,
        spans: PhysicalStringParameterSpans,
        dc_blocker: &DcBlocker,
    ) -> Result<StringCoefficientPair, ProcessError> {
        if let Some(constant) = self.constant {
            return Ok(constant);
        }
        StringCoefficientPair::evaluate(
            sample_rate,
            max_delay_frames,
            spans.base.value_at(index, frames),
            spans.decay_seconds.value_at(index, frames),
            spans.brightness.value_at(index, frames),
            spans.stiffness.value_at(index, frames),
            dc_blocker,
        )
    }
}

fn second_ratio() -> f32 {
    crate::compiler::cents_to_ratio(SECOND_POLARIZATION_CENTS)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn evaluate_coefficients(
    sample_rate: f32,
    max_delay_frames: f32,
    frequency: f32,
    decay_seconds: f32,
    brightness: f32,
    stiffness: f32,
    dc_blocker: &DcBlocker,
) -> Result<PhysicalStringCoefficients, ProcessError> {
    if !frequency.is_finite()
        || frequency <= 0.0
        || !decay_seconds.is_finite()
        || decay_seconds <= 0.0
    {
        return Err(ProcessError::InvalidFrequency);
    }
    let omega = std::f64::consts::TAU * f64::from(frequency) / f64::from(sample_rate);
    if !omega.is_finite() || omega <= 0.0 || omega >= std::f64::consts::PI {
        return Err(ProcessError::InvalidFrequency);
    }
    let lowpass_coefficient = DAMPING_SCALE * (1.0 - brightness);
    let dispersion_coefficient = DISPERSION_SCALE * stiffness;

    let (sin, cos) = omega.sin_cos();
    let lowpass_delay = (f64::from(lowpass_coefficient) * sin)
        .atan2(1.0 - f64::from(lowpass_coefficient) * cos)
        / omega;
    let dispersion_delay = 1.0
        - 2.0 / omega
            * (f64::from(dispersion_coefficient) * sin)
                .atan2(1.0 + f64::from(dispersion_coefficient) * cos);
    let dc_delay = -dc_blocker.phase_lead_rad(omega) / omega;

    let period = f64::from(sample_rate) / f64::from(frequency);
    let dispersion_count = DISPERSION_STAGES as f64;
    let filter_delay = lowpass_delay + dispersion_count * dispersion_delay + dc_delay;
    let mut delay = period - filter_delay;
    for _ in 0..3 {
        let interpolated = thiran1_phase_delay(delay as f32, omega)?;
        delay += period - (interpolated + filter_delay);
    }
    let delay_frames = delay.max(f64::from(MINIMUM_DELAY_FRAMES)) as f32;
    if !delay_frames.is_finite() || delay_frames + 3.0 >= max_delay_frames {
        return Err(ProcessError::invalid_state());
    }

    let loop_gain = db_to_linear(-60.0 / (frequency * decay_seconds));
    let cos_omega = cos as f32;
    let lowpass_magnitude = (1.0 - lowpass_coefficient)
        / (1.0 - 2.0 * lowpass_coefficient * cos_omega + lowpass_coefficient * lowpass_coefficient)
            .sqrt();
    if !loop_gain.is_finite() || !lowpass_magnitude.is_finite() || lowpass_magnitude <= 0.0 {
        return Err(ProcessError::non_finite());
    }
    let feedback = (loop_gain / lowpass_magnitude).min(MAX_FEEDBACK);
    if !feedback.is_finite() {
        return Err(ProcessError::non_finite());
    }
    Ok(PhysicalStringCoefficients {
        delay_frames,
        feedback,
        lowpass_coefficient,
        dispersion_coefficient,
    })
}

#[cfg(test)]
mod tests {
    use super::{COUPLING_SCALE, PhysicalStringRuntime};
    use crate::compiler::{
        CompiledPhysicalExciter, CompiledPhysicalString, CompiledPhysicalStringParameters,
    };
    use crate::parameter::ParameterHandle;
    use crate::process::{ProcessError, ProcessSpec};
    use crate::runtime::modulation::{LayerGeneratorTargetSpan, ValueSpan};

    fn compiled() -> CompiledPhysicalString {
        CompiledPhysicalString {
            exciter: CompiledPhysicalExciter::Impulse,
            parameters: CompiledPhysicalStringParameters {
                decay_seconds: ParameterHandle::new(0),
                brightness: ParameterHandle::new(1),
                stiffness: ParameterHandle::new(2),
                coupling: ParameterHandle::new(3),
                body_resonance: ParameterHandle::new(4),
            },
            pick_position: 0.2,
            layer_hash: 7,
            effective_max_frequency: 21_600.0,
        }
    }

    fn targets(
        brightness: f32,
        stiffness: f32,
        coupling: f32,
        body_resonance: f32,
    ) -> LayerGeneratorTargetSpan {
        LayerGeneratorTargetSpan::PhysicalString {
            decay_seconds: ValueSpan::linear(4.0, 4.0),
            brightness: ValueSpan::linear(brightness, brightness),
            stiffness: ValueSpan::linear(stiffness, stiffness),
            coupling: ValueSpan::linear(coupling, coupling),
            body_resonance: ValueSpan::linear(body_resonance, body_resonance),
        }
    }

    fn render_stereo(
        runtime: &mut PhysicalStringRuntime,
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
    fn string_is_finite_and_reset_repeats() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("spec");
        let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0);
        let targets = targets(0.5, 0.5, 0.25, 0.0);
        let (first, _) = render_stereo(&mut runtime, 257, 69, &targets);
        assert!(first.iter().all(|sample| sample.is_finite()));
        runtime.start(3, 1.0);
        let (second, _) = render_stereo(&mut runtime, 257, 69, &targets);
        assert_eq!(first, second);
    }

    #[test]
    fn frequency_limit_is_enforced() {
        let spec = ProcessSpec::new(48_000.0, 64, 0, 2).expect("spec");
        let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0);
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
                &targets(0.5, 0.5, 0.0, 0.0),
                &mut mono,
                &mut left,
                &mut right,
            ),
            Err(ProcessError::InvalidFrequency)
        );
    }

    #[test]
    fn coupling_moves_energy_at_the_givens_rotation_scale() {
        let spec = ProcessSpec::new(48_000.0, 8_192, 0, 2).expect("spec");
        let render = |coupling: f32| {
            let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
            runtime.start(3, 1.0);
            render_stereo(&mut runtime, 8_192, 45, &targets(0.6, 0.2, coupling, 0.0)).0
        };
        let uncoupled = render(0.0);
        let coupled = render(1.0);
        let difference: f32 = uncoupled
            .iter()
            .zip(&coupled)
            .map(|(uncoupled, coupled)| (coupled - uncoupled) * (coupled - uncoupled))
            .sum();
        let energy: f32 = uncoupled.iter().map(|sample| sample * sample).sum();
        let ratio = difference / energy;
        let expected_scale = COUPLING_SCALE * COUPLING_SCALE;
        assert!(
            ratio > expected_scale * 0.2,
            "coupling moved {ratio} of the energy, below 20% of theta^2={expected_scale}"
        );
    }

    #[test]
    fn body_resonance_adds_low_band_energy() {
        let spec = ProcessSpec::new(48_000.0, 8_192, 0, 2).expect("spec");
        let render = |body_resonance: f32| {
            let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
            runtime.start(3, 1.0);
            render_stereo(
                &mut runtime,
                8_192,
                45,
                &targets(0.6, 0.2, 0.0, body_resonance),
            )
            .0
        };
        let dry = render(0.0);
        let body = render(1.0);
        assert!(band_energy(&body, 110.0) > band_energy(&dry, 110.0) * 1.5);
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn loop_dc_blocker_settles_the_tail() {
        let spec = ProcessSpec::new(48_000.0, 4_096, 0, 2).expect("spec");
        let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0);
        let mut tail = Vec::new();
        let targets = targets(0.5, 0.3, 0.0, 0.0);
        for _ in 0..48 {
            let (left, _) = render_stereo(&mut runtime, 4_096, 45, &targets);
            tail.extend(left);
        }
        let settled = &tail[48_000..];
        let mean = settled.iter().sum::<f32>() / settled.len() as f32;
        assert!(mean.abs() < 1.0e-4, "residual DC {mean}");
    }

    #[test]
    fn long_decay_keeps_more_feedback_tail_energy() {
        let spec = ProcessSpec::new(48_000.0, 8_192, 0, 2).expect("spec");
        let render = |decay_seconds: f32| {
            let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
            runtime.start(3, 1.0);
            let targets = LayerGeneratorTargetSpan::PhysicalString {
                decay_seconds: ValueSpan::linear(decay_seconds, decay_seconds),
                brightness: ValueSpan::linear(0.5, 0.5),
                stiffness: ValueSpan::linear(0.0, 0.0),
                coupling: ValueSpan::linear(0.0, 0.0),
                body_resonance: ValueSpan::linear(0.0, 0.0),
            };
            render_stereo(&mut runtime, 8_192, 69, &targets).0
        };
        let short = render(0.25);
        let long = render(5.0);
        let short_tail: f64 = short[2_048..]
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum();
        let long_tail: f64 = long[2_048..]
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum();
        assert!(long_tail > short_tail * 2.0);
    }

    #[test]
    fn brightness_changes_feedback_tail_energy() {
        let spec = ProcessSpec::new(48_000.0, 4_096, 0, 2).expect("spec");
        let render = |brightness: f32| {
            let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
            runtime.start(3, 1.0);
            render_stereo(&mut runtime, 4_096, 69, &targets(brightness, 0.0, 0.0, 0.0)).0
        };
        let dark = render(0.0);
        let bright = render(1.0);
        let dark_tail: f32 = dark[512..].iter().map(|sample| sample * sample).sum();
        let bright_tail: f32 = bright[512..].iter().map(|sample| sample * sample).sum();
        assert!(bright_tail > dark_tail * 1.5);
    }

    #[test]
    fn rendered_pitch_matches_the_requested_frequency() {
        for (note, expected) in [(33_u8, 55.0_f64), (57, 220.0), (69, 440.0)] {
            for brightness in [0.2_f32, 0.8] {
                for stiffness in [0.0_f32, 0.7] {
                    let cents =
                        rendered_pitch_cents(note, expected, brightness, stiffness, 4.0, 32_768);
                    assert!(
                        cents.abs() <= 1.0,
                        "note {note} brightness {brightness} stiffness {stiffness}: {cents} cents"
                    );
                }
            }
        }
    }

    #[test]
    fn rendered_high_pitch_matches_the_requested_frequency() {
        for (note, expected) in [(93_u8, 1_760.0_f64), (105, 3_520.0)] {
            for stiffness in [0.0_f32, 0.7] {
                let cents = rendered_pitch_cents(note, expected, 0.8, stiffness, 20.0, 65_536);
                assert!(
                    cents.abs() <= 1.0,
                    "note {note} stiffness {stiffness}: {cents} cents"
                );
            }
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn rendered_pitch_cents(
        note: u8,
        expected: f64,
        brightness: f32,
        stiffness: f32,
        decay_seconds: f32,
        frames: usize,
    ) -> f32 {
        let spec = ProcessSpec::new(48_000.0, frames, 0, 2).expect("spec");
        let mut runtime = PhysicalStringRuntime::new(&compiled(), spec).expect("runtime");
        runtime.start(3, 1.0);
        let targets = LayerGeneratorTargetSpan::PhysicalString {
            decay_seconds: ValueSpan::linear(decay_seconds, decay_seconds),
            brightness: ValueSpan::linear(brightness, brightness),
            stiffness: ValueSpan::linear(stiffness, stiffness),
            coupling: ValueSpan::linear(0.0, 0.0),
            body_resonance: ValueSpan::linear(0.0, 0.0),
        };
        let (samples, _) = render_stereo(&mut runtime, frames, note, &targets);
        let measured = measure_fundamental(&samples, expected);
        (1_200.0 * (measured / expected).log2()) as f32
    }

    /// Measure the fundamental from the phase advance of a band-passed copy.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn measure_fundamental(samples: &[f32], expected: f64) -> f64 {
        use crate::runtime::dsp::{SvfCoefficients, SvfFilter, SvfMode};
        const SAMPLE_RATE: f64 = 48_000.0;
        let coefficients =
            SvfCoefficients::compute(SAMPLE_RATE, SvfMode::BandPass, expected as f32, 10.0, 0.0);
        let mut filter = SvfFilter::default();
        let filtered = samples
            .iter()
            .map(|sample| filter.process_with_coeffs(*sample, &coefficients))
            .collect::<Vec<_>>();
        let period = (SAMPLE_RATE / expected).round() as usize;
        let hop = period.max(2);
        let window = (8 * hop).max(8);
        let phase_at = |start: usize| {
            let mut real = 0.0;
            let mut imaginary = 0.0;
            for (offset, sample) in filtered[start..start + window].iter().enumerate() {
                let phase =
                    std::f64::consts::TAU * expected * (start + offset) as f64 / SAMPLE_RATE;
                let value = f64::from(*sample);
                real += value * phase.cos();
                imaginary -= value * phase.sin();
            }
            imaginary.atan2(real)
        };
        let mut estimates = Vec::new();
        let mut start = 10 * period;
        while start + window + hop <= filtered.len() && estimates.len() < 8 {
            let first = phase_at(start);
            let second = phase_at(start + hop);
            let advance = (second - first + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU)
                - std::f64::consts::PI;
            let hop_frames = hop as f64;
            estimates.push(expected + advance * SAMPLE_RATE / (std::f64::consts::TAU * hop_frames));
            start += hop;
        }
        assert!(!estimates.is_empty(), "no phase advance was measured");
        estimates.sort_by(f64::total_cmp);
        estimates[estimates.len() / 2]
    }

    fn band_energy(samples: &[f32], frequency: f32) -> f32 {
        use crate::runtime::dsp::{SvfCoefficients, SvfFilter, SvfMode};
        let coefficients =
            SvfCoefficients::compute(48_000.0, SvfMode::BandPass, frequency, 5.0, 0.0);
        let mut filter = SvfFilter::default();
        samples
            .iter()
            .map(|sample| {
                let filtered = filter.process_with_coeffs(*sample, &coefficients);
                filtered * filtered
            })
            .sum()
    }
}
