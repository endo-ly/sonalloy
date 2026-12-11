use crate::compiler::{
    CompiledReverbProcessor, CompiledReverbTopology, ReverbEarlyTap, ReverbOutputTap,
    ReverbTapSource,
};
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::interpolation::cubic_interpolate;
use super::ValueSpan;
use super::biquad::{OnePoleState, flush_denormal, one_pole_coeff};

const INPUT_DIFFUSION_COEFFICIENTS: [f32; 4] = [0.75, 0.75, 0.625, 0.625];
const TANK_FIRST_DIFFUSION_COEFFICIENT: f32 = 0.7;
const TANK_SECOND_DIFFUSION_COEFFICIENT: f32 = 0.5;
const OUTPUT_GAIN: f32 = 0.6;
const MAX_DAMPING_HZ: f32 = 18_000.0;
const DAMPING_RANGE: f32 = 30.0;
const HADAMARD_NORMALIZATION: f32 = 0.353_553_4;

pub(crate) enum ReverbRuntime {
    Plate(PlateReverbRuntime),
    Hall(HadamardFdnReverbRuntime),
}

impl ReverbRuntime {
    pub(crate) fn new(compiled: &CompiledReverbProcessor) -> Self {
        match &compiled.topology {
            CompiledReverbTopology::Plate {
                input_diffusion_left,
                input_diffusion_right,
                tank_left_lengths,
                tank_right_lengths,
                left_output_taps,
                right_output_taps,
                lfo_increments,
                primary_excursion,
                secondary_excursion,
            } => Self::Plate(PlateReverbRuntime {
                front: ReverbFrontEnd::new(compiled, *input_diffusion_left, *input_diffusion_right),
                left_tank: Tank::new(*tank_left_lengths, *primary_excursion, *secondary_excursion),
                right_tank: Tank::new(
                    *tank_right_lengths,
                    *primary_excursion,
                    *secondary_excursion,
                ),
                left_output_taps: *left_output_taps,
                right_output_taps: *right_output_taps,
                lfo_phases: [0.0, 0.25, 0.5, 0.75],
                lfo_increments: *lfo_increments,
                primary_excursion: *primary_excursion,
                secondary_excursion: *secondary_excursion,
            }),
            CompiledReverbTopology::Hall {
                input_diffusion_left,
                input_diffusion_right,
                delay_lengths,
                lfo_increments,
                modulation_excursion,
                reference_delay_frames,
            } => Self::Hall(HadamardFdnReverbRuntime {
                front: ReverbFrontEnd::new(compiled, *input_diffusion_left, *input_diffusion_right),
                lines: std::array::from_fn(|index| {
                    DelayLine::with_extra_capacity(delay_lengths[index], *modulation_excursion)
                }),
                damping: [OnePoleState::default(); 8],
                low_cut: [OnePoleState::default(); 8],
                lfo_phases: std::array::from_fn(|index| {
                    #[allow(clippy::cast_precision_loss)]
                    {
                        index as f32 / 8.0
                    }
                }),
                lfo_increments: *lfo_increments,
                modulation_excursion: *modulation_excursion,
                reference_delay_frames: *reference_delay_frames,
                delay_lengths: *delay_lengths,
                cached_decay: f32::NAN,
                feedback_gains: [0.0; 8],
            }),
        }
    }

    pub(crate) fn process(
        &mut self,
        decay: ValueSpan,
        damping: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        match self {
            Self::Plate(runtime) => runtime.process(decay, damping, width, mix, left, right),
            Self::Hall(runtime) => runtime.process(decay, damping, width, mix, left, right),
        }
    }

    pub(crate) fn reset(&mut self) {
        match self {
            Self::Plate(runtime) => runtime.reset(),
            Self::Hall(runtime) => runtime.reset(),
        }
    }
}

struct ReverbFrontEnd {
    pre_delay_left: DelayLine,
    pre_delay_right: DelayLine,
    pre_delay_frames: usize,
    er_left: EarlyReflectionLine,
    er_right: EarlyReflectionLine,
    er_left_taps: [ReverbEarlyTap; 6],
    er_right_taps: [ReverbEarlyTap; 6],
    er_normalization: f32,
    input_bandwidth_left: OnePoleState,
    input_bandwidth_right: OnePoleState,
    input_bandwidth_coeff: f32,
    diffusion_left: [Allpass; 4],
    diffusion_right: [Allpass; 4],
    low_cut_coeff: f32,
    early_reflections_mix: f32,
    sample_rate: f32,
}

struct FrontEndOutput {
    early_left: f32,
    early_right: f32,
    diffused_left: f32,
    diffused_right: f32,
}

impl ReverbFrontEnd {
    fn new(
        compiled: &CompiledReverbProcessor,
        diffusion_left: [usize; 4],
        diffusion_right: [usize; 4],
    ) -> Self {
        Self {
            pre_delay_left: DelayLine::new(compiled.pre_delay_frames),
            pre_delay_right: DelayLine::new(compiled.pre_delay_frames),
            pre_delay_frames: compiled.pre_delay_frames,
            er_left: EarlyReflectionLine::new(compiled.er_left_taps, compiled.er_right_taps),
            er_right: EarlyReflectionLine::new(compiled.er_right_taps, compiled.er_left_taps),
            er_left_taps: compiled.er_left_taps,
            er_right_taps: compiled.er_right_taps,
            er_normalization: compiled.er_normalization,
            input_bandwidth_left: OnePoleState::default(),
            input_bandwidth_right: OnePoleState::default(),
            input_bandwidth_coeff: compiled.input_bandwidth_coeff,
            diffusion_left: std::array::from_fn(|index| {
                Allpass::new(
                    diffusion_left[index],
                    INPUT_DIFFUSION_COEFFICIENTS[index],
                    0.0,
                )
            }),
            diffusion_right: std::array::from_fn(|index| {
                Allpass::new(
                    diffusion_right[index],
                    INPUT_DIFFUSION_COEFFICIENTS[index],
                    0.0,
                )
            }),
            low_cut_coeff: compiled.low_cut_coeff,
            early_reflections_mix: compiled.early_reflections_mix,
            sample_rate: compiled.sample_rate,
        }
    }

    fn process(&mut self, left: f32, right: f32) -> Result<FrontEndOutput, ProcessError> {
        let pre_left = if self.pre_delay_frames == 0 {
            left
        } else {
            self.pre_delay_left.process(left)?
        };
        let pre_right = if self.pre_delay_frames == 0 {
            right
        } else {
            self.pre_delay_right.process(right)?
        };

        self.er_left.write(pre_left);
        self.er_right.write(pre_right);
        let early_left = self.er_normalization
            * sum_early_taps(&self.er_left, &self.er_right, &self.er_left_taps)?;
        let early_right = self.er_normalization
            * sum_early_taps(&self.er_right, &self.er_left, &self.er_right_taps)?;

        let bandwidth_left = self
            .input_bandwidth_left
            .process_lp(pre_left, self.input_bandwidth_coeff);
        let bandwidth_right = self
            .input_bandwidth_right
            .process_lp(pre_right, self.input_bandwidth_coeff);
        let mut diffused_left = bandwidth_left;
        let mut diffused_right = bandwidth_right;
        for allpass in &mut self.diffusion_left {
            diffused_left = allpass.process(diffused_left, 0.0)?;
        }
        for allpass in &mut self.diffusion_right {
            diffused_right = allpass.process(diffused_right, 0.0)?;
        }

        Ok(FrontEndOutput {
            early_left,
            early_right,
            diffused_left,
            diffused_right,
        })
    }

    fn reset(&mut self) {
        self.pre_delay_left.reset();
        self.pre_delay_right.reset();
        self.er_left.reset();
        self.er_right.reset();
        self.input_bandwidth_left.reset();
        self.input_bandwidth_right.reset();
        for allpass in &mut self.diffusion_left {
            allpass.reset();
        }
        for allpass in &mut self.diffusion_right {
            allpass.reset();
        }
    }
}

pub(crate) struct PlateReverbRuntime {
    front: ReverbFrontEnd,
    left_tank: Tank,
    right_tank: Tank,
    left_output_taps: [ReverbOutputTap; 7],
    right_output_taps: [ReverbOutputTap; 7],
    lfo_phases: [f32; 4],
    lfo_increments: [f32; 4],
    primary_excursion: f32,
    secondary_excursion: f32,
}

impl PlateReverbRuntime {
    pub(crate) fn process(
        &mut self,
        decay: ValueSpan,
        damping: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let decay = decay.value_at(index, left.len());
            let damping = damping.value_at(index, left.len());
            let width = width.value_at(index, left.len());
            let mix = mix.value_at(index, left.len());
            let dry_left = left[index];
            let dry_right = right[index];
            if ![dry_left, dry_right, decay, damping, width, mix]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(non_finite());
            }
            let front = self.front.process(dry_left, dry_right)?;
            let feedback = decay.clamp(0.0, 0.98);
            let damping_coeff = damping_coefficient(damping, self.front.sample_rate);
            let previous_left = self.left_tank.feedback();
            let previous_right = self.right_tank.feedback();
            let left_first = modulation_offset(self.lfo_phases[0], self.primary_excursion);
            let right_first = modulation_offset(self.lfo_phases[1], self.primary_excursion);
            let left_second = modulation_offset(self.lfo_phases[2], self.secondary_excursion);
            let right_second = modulation_offset(self.lfo_phases[3], self.secondary_excursion);

            self.left_tank.process(
                front.diffused_left + previous_right * feedback,
                damping_coeff,
                self.front.low_cut_coeff,
                feedback,
                left_first,
                left_second,
            )?;
            self.right_tank.process(
                front.diffused_right + previous_left * feedback,
                damping_coeff,
                self.front.low_cut_coeff,
                feedback,
                right_first,
                right_second,
            )?;

            let late_left =
                sum_output_taps(&self.left_output_taps, &self.left_tank, &self.right_tank)?;
            let late_right =
                sum_output_taps(&self.right_output_taps, &self.left_tank, &self.right_tank)?;
            let (wet_left, wet_right) = blend(
                front.early_left,
                front.early_right,
                late_left,
                late_right,
                self.front.early_reflections_mix,
                width,
            );
            left[index] = dry_left + (wet_left - dry_left) * mix;
            right[index] = dry_right + (wet_right - dry_right) * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            for (phase, increment) in self.lfo_phases.iter_mut().zip(self.lfo_increments) {
                *phase = (*phase + increment).fract();
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.front.reset();
        self.left_tank.reset();
        self.right_tank.reset();
        self.lfo_phases = [0.0, 0.25, 0.5, 0.75];
    }
}

pub(crate) struct HadamardFdnReverbRuntime {
    front: ReverbFrontEnd,
    lines: [DelayLine; 8],
    damping: [OnePoleState; 8],
    low_cut: [OnePoleState; 8],
    lfo_phases: [f32; 8],
    lfo_increments: [f32; 8],
    modulation_excursion: f32,
    reference_delay_frames: f32,
    delay_lengths: [usize; 8],
    cached_decay: f32,
    feedback_gains: [f32; 8],
}

impl HadamardFdnReverbRuntime {
    pub(crate) fn process(
        &mut self,
        decay: ValueSpan,
        damping: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let decay = decay.value_at(index, left.len());
            let damping = damping.value_at(index, left.len());
            let width = width.value_at(index, left.len());
            let mix = mix.value_at(index, left.len());
            let dry_left = left[index];
            let dry_right = right[index];
            if ![dry_left, dry_right, decay, damping, width, mix]
                .into_iter()
                .all(f32::is_finite)
            {
                return Err(non_finite());
            }
            let front = self.front.process(dry_left, dry_right)?;
            let damping_coeff = damping_coefficient(damping, self.front.sample_rate);
            self.update_feedback_gains(decay);

            let mut delayed = [0.0; 8];
            for (channel, value) in delayed.iter_mut().enumerate() {
                let offset = modulation_offset(self.lfo_phases[channel], self.modulation_excursion);
                *value = self.lines[channel].read_modulated(offset)?;
            }
            let mut feedback = [0.0; 8];
            for channel in 0..8 {
                let damped = self.damping[channel].process_lp(delayed[channel], damping_coeff);
                let filtered = self.low_cut[channel].process_hp(damped, self.front.low_cut_coeff);
                feedback[channel] = self.feedback_gains[channel] * filtered;
            }
            hadamard8(&mut feedback);
            for value in &mut feedback {
                *value *= HADAMARD_NORMALIZATION;
            }

            let input_scale = 0.5;
            let injections = [
                input_scale * front.diffused_left,
                input_scale * front.diffused_right,
                input_scale * front.diffused_left,
                -input_scale * front.diffused_right,
                -input_scale * front.diffused_left,
                input_scale * front.diffused_right,
                -input_scale * front.diffused_left,
                -input_scale * front.diffused_right,
            ];
            for channel in 0..8 {
                self.lines[channel].write(injections[channel] + feedback[channel])?;
            }

            let late_left = 0.40
                * (delayed[0] + delayed[2] - delayed[4]
                    + delayed[6]
                    + 0.5 * (delayed[1] - delayed[5]));
            let late_right = 0.40
                * (delayed[1] - delayed[3]
                    + delayed[5]
                    + delayed[7]
                    + 0.5 * (delayed[0] - delayed[4]));
            let (wet_left, wet_right) = blend(
                front.early_left,
                front.early_right,
                late_left,
                late_right,
                self.front.early_reflections_mix,
                width,
            );
            left[index] = dry_left + (wet_left - dry_left) * mix;
            right[index] = dry_right + (wet_right - dry_right) * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            for (phase, increment) in self.lfo_phases.iter_mut().zip(self.lfo_increments) {
                *phase = (*phase + increment).fract();
            }
        }
        Ok(())
    }

    fn update_feedback_gains(&mut self, decay: f32) {
        if self.cached_decay.to_bits() == decay.to_bits() {
            return;
        }
        self.cached_decay = decay;
        for channel in 0..8 {
            #[allow(clippy::cast_precision_loss)]
            let length_ratio = self.delay_lengths[channel] as f32 / self.reference_delay_frames;
            self.feedback_gains[channel] = if decay <= 1.0e-6 {
                0.0
            } else {
                decay.powf(length_ratio).min(0.995)
            };
        }
    }

    pub(crate) fn reset(&mut self) {
        self.front.reset();
        for line in &mut self.lines {
            line.reset();
        }
        for state in &mut self.damping {
            state.reset();
        }
        for state in &mut self.low_cut {
            state.reset();
        }
        self.lfo_phases = std::array::from_fn(|index| {
            #[allow(clippy::cast_precision_loss)]
            {
                index as f32 / 8.0
            }
        });
        self.cached_decay = f32::NAN;
        self.feedback_gains = [0.0; 8];
    }
}

struct EarlyReflectionLine {
    buffer: Vec<f32>,
    write_position: usize,
}

impl EarlyReflectionLine {
    fn new(left_taps: [ReverbEarlyTap; 6], right_taps: [ReverbEarlyTap; 6]) -> Self {
        let maximum = left_taps
            .iter()
            .chain(right_taps.iter())
            .map(|tap| tap.delay_frames)
            .max()
            .unwrap_or(1);
        Self {
            buffer: vec![0.0; maximum.saturating_add(2).max(2)],
            write_position: 0,
        }
    }

    fn write(&mut self, primary: f32) {
        self.buffer[self.write_position] = primary;
        self.write_position = (self.write_position + 1) % self.buffer.len();
    }

    fn tap(&self, delay_frames: usize) -> Result<f32, ProcessError> {
        if delay_frames == 0 || delay_frames > self.buffer.len() {
            return Err(invalid_state());
        }
        let position = (self.write_position + self.buffer.len() - delay_frames) % self.buffer.len();
        finite(self.buffer[position])
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write_position = 0;
    }
}

fn sum_early_taps(
    primary: &EarlyReflectionLine,
    cross: &EarlyReflectionLine,
    taps: &[ReverbEarlyTap; 6],
) -> Result<f32, ProcessError> {
    let mut sum = 0.0;
    for tap in taps {
        let line = if tap.cross_channel { cross } else { primary };
        sum += tap.gain * line.tap(tap.delay_frames)?;
    }
    finite(sum)
}

struct Tank {
    modulated_allpass: Allpass,
    long_delay: DelayLine,
    damping: OnePoleState,
    low_cut: OnePoleState,
    second_allpass: Allpass,
    output_delay: DelayLine,
    last_output: f32,
}

impl Tank {
    fn new(lengths: [usize; 4], primary_excursion: f32, secondary_excursion: f32) -> Self {
        let [modulated_allpass, long_delay, second_allpass, output_delay] = lengths;
        Self {
            modulated_allpass: Allpass::new(
                modulated_allpass,
                TANK_FIRST_DIFFUSION_COEFFICIENT,
                primary_excursion,
            ),
            long_delay: DelayLine::new(long_delay),
            damping: OnePoleState::default(),
            low_cut: OnePoleState::default(),
            second_allpass: Allpass::new(
                second_allpass,
                TANK_SECOND_DIFFUSION_COEFFICIENT,
                secondary_excursion,
            ),
            output_delay: DelayLine::new(output_delay),
            last_output: 0.0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process(
        &mut self,
        input: f32,
        damping_coeff: f32,
        low_cut_coeff: f32,
        feedback: f32,
        first_modulation: f32,
        second_modulation: f32,
    ) -> Result<(), ProcessError> {
        let first = self.modulated_allpass.process(input, first_modulation)?;
        let long = self.long_delay.process(first)?;
        let damped = self.damping.process_lp(long, damping_coeff);
        let filtered = self.low_cut.process_hp(damped, low_cut_coeff);
        let second = self
            .second_allpass
            .process(filtered * feedback, second_modulation)?;
        self.last_output = flush_denormal(self.output_delay.process(second)?);
        finite(self.last_output)?;
        Ok(())
    }

    fn feedback(&self) -> f32 {
        self.last_output
    }

    fn tap(&self, source: ReverbTapSource, delay_frames: usize) -> Result<f32, ProcessError> {
        match source {
            ReverbTapSource::LeftLongDelay | ReverbTapSource::RightLongDelay => {
                self.long_delay.tap(delay_frames)
            }
            ReverbTapSource::LeftTankAllpass | ReverbTapSource::RightTankAllpass => {
                self.second_allpass.tap(delay_frames)
            }
            ReverbTapSource::LeftOutputDelay | ReverbTapSource::RightOutputDelay => {
                self.output_delay.tap(delay_frames)
            }
        }
    }

    fn reset(&mut self) {
        self.modulated_allpass.reset();
        self.long_delay.reset();
        self.damping.reset();
        self.low_cut.reset();
        self.second_allpass.reset();
        self.output_delay.reset();
        self.last_output = 0.0;
    }
}

fn sum_output_taps(
    taps: &[ReverbOutputTap; 7],
    left: &Tank,
    right: &Tank,
) -> Result<f32, ProcessError> {
    let mut sum = 0.0;
    for tap in taps {
        let value = match tap.source {
            ReverbTapSource::LeftLongDelay
            | ReverbTapSource::LeftTankAllpass
            | ReverbTapSource::LeftOutputDelay => left.tap(tap.source, tap.delay_frames)?,
            ReverbTapSource::RightLongDelay
            | ReverbTapSource::RightTankAllpass
            | ReverbTapSource::RightOutputDelay => right.tap(tap.source, tap.delay_frames)?,
        };
        sum += f32::from(tap.sign) * value;
    }
    finite(OUTPUT_GAIN * sum)
}

fn blend(
    early_left: f32,
    early_right: f32,
    late_left: f32,
    late_right: f32,
    early_reflections_mix: f32,
    width: f32,
) -> (f32, f32) {
    let early = early_reflections_mix;
    let wet_left = early_left * early + late_left * (1.0 - 0.35 * early);
    let wet_right = early_right * early + late_right * (1.0 - 0.35 * early);
    let mid = f32::midpoint(wet_left, wet_right);
    (
        mid + width * (wet_left - mid),
        mid + width * (wet_right - mid),
    )
}

fn damping_coefficient(damping: f32, sample_rate: f32) -> f32 {
    let frequency =
        (MAX_DAMPING_HZ * DAMPING_RANGE.powf(-damping.clamp(0.0, 1.0))).min(sample_rate * 0.45);
    one_pole_coeff(frequency, sample_rate)
}

fn modulation_offset(phase: f32, excursion: f32) -> f32 {
    f32::midpoint(1.0, (std::f32::consts::TAU * phase).sin()) * excursion
}

fn hadamard8(values: &mut [f32; 8]) {
    for stride in [1_usize, 2, 4] {
        let mut start = 0;
        while start < 8 {
            for index in start..start + stride {
                let a = values[index];
                let b = values[index + stride];
                values[index] = a + b;
                values[index + stride] = a - b;
            }
            start += stride * 2;
        }
    }
}

struct Allpass {
    delay: DelayLine,
    coefficient: f32,
}

impl Allpass {
    fn new(delay_frames: usize, coefficient: f32, modulation_excursion: f32) -> Self {
        Self {
            delay: DelayLine::with_extra_capacity(delay_frames, modulation_excursion),
            coefficient,
        }
    }

    fn process(&mut self, input: f32, modulation: f32) -> Result<f32, ProcessError> {
        let delayed = self.delay.read_modulated(modulation)?;
        let written = input + self.coefficient * delayed;
        let output = delayed - self.coefficient * written;
        self.delay.write(written)?;
        finite(output)
    }

    fn tap(&self, delay: usize) -> Result<f32, ProcessError> {
        self.delay.tap(delay)
    }

    fn reset(&mut self) {
        self.delay.reset();
    }
}

struct DelayLine {
    buffer: Vec<f32>,
    read_position: usize,
    write_position: usize,
    write_offset: usize,
}

impl DelayLine {
    fn new(delay_frames: usize) -> Self {
        Self::with_extra_capacity(delay_frames, 0.0)
    }

    fn with_extra_capacity(delay_frames: usize, extra_frames: f32) -> Self {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let extra_frames = extra_frames.max(0.0).ceil() as usize + 3;
        let capacity = delay_frames.max(1).saturating_add(extra_frames);
        Self {
            buffer: vec![0.0; capacity],
            read_position: 0,
            write_position: delay_frames % capacity,
            write_offset: delay_frames % capacity,
        }
    }

    fn read_current(&mut self) -> Result<f32, ProcessError> {
        let value = self.buffer[self.read_position];
        self.read_position = (self.read_position + 1) % self.buffer.len();
        finite(value)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn read_modulated(&mut self, offset: f32) -> Result<f32, ProcessError> {
        if !offset.is_finite() || offset.abs() >= self.buffer.len() as f32 {
            return Err(invalid_state());
        }
        let position =
            (self.read_position as f64 - f64::from(offset)).rem_euclid(self.buffer.len() as f64);
        let index = position.floor() as usize;
        let fraction = (position - position.floor()) as f32;
        let length = self.buffer.len();
        let value = cubic_interpolate(
            self.buffer[(index + length - 1) % length],
            self.buffer[index],
            self.buffer[(index + 1) % length],
            self.buffer[(index + 2) % length],
            fraction,
        );
        self.read_position = (self.read_position + 1) % length;
        finite(value)
    }

    fn write(&mut self, value: f32) -> Result<(), ProcessError> {
        if !value.is_finite() {
            return Err(non_finite());
        }
        self.buffer[self.write_position] = value;
        self.write_position = (self.write_position + 1) % self.buffer.len();
        Ok(())
    }

    fn process(&mut self, value: f32) -> Result<f32, ProcessError> {
        let delayed = self.read_current()?;
        self.write(value)?;
        Ok(delayed)
    }

    fn tap(&self, delay: usize) -> Result<f32, ProcessError> {
        if delay >= self.buffer.len() {
            return Err(invalid_state());
        }
        let position = (self.read_position + self.buffer.len() - delay) % self.buffer.len();
        finite(self.buffer[position])
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.read_position = 0;
        self.write_position = self.write_offset;
    }
}

fn finite(value: f32) -> Result<f32, ProcessError> {
    if value.is_finite() {
        Ok(value)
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
    use std::path::PathBuf;

    use super::{DelayLine, ReverbRuntime};
    use crate::compiler::tests::{context, definition};
    use crate::compiler::{CompiledProcessorKind, CompiledReverbProcessor, compile_instrument};
    use crate::definition::{ProcessorDefinition, ReverbProcessorDefinition, ReverbTopology};
    use crate::process::ProcessSpec;
    use crate::runtime::interpolation::cubic_interpolate;
    use crate::runtime::modulation::ValueSpan;

    fn compiled(
        topology: ReverbTopology,
        sample_rate: f64,
        low_cut_hz: f32,
    ) -> CompiledReverbProcessor {
        let mut source = definition();
        source
            .global_processors
            .push(ProcessorDefinition::Reverb(ReverbProcessorDefinition {
                id: "space".to_owned(),
                topology,
                pre_delay_seconds: 0.0,
                decay: 0.8,
                damping: 0.3,
                width: 1.0,
                low_cut_hz,
                early_reflections_mix: 0.25,
                mix: 1.0,
            }));
        let mut context = context();
        context.process_spec =
            ProcessSpec::new(sample_rate, 257, 0, 2).expect("valid process spec");
        context.definition_base_dir = PathBuf::from(".");
        let compiled = compile_instrument(&source, &context)
            .instrument
            .expect("reverb compiles");
        let CompiledProcessorKind::Reverb(reverb) = &compiled.global_processors[0].processor else {
            panic!("global processor is a reverb");
        };
        reverb.clone()
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn render(
        runtime: &mut ReverbRuntime,
        left: &mut [f32],
        right: &mut [f32],
        decay: f32,
        damping: f32,
        mix: f32,
    ) {
        runtime
            .process(
                span(decay),
                span(damping),
                span(1.0),
                span(mix),
                left,
                right,
            )
            .expect("reverb processes");
    }

    fn render_chunked(
        runtime: &mut ReverbRuntime,
        left: &mut [f32],
        right: &mut [f32],
        chunk: usize,
    ) {
        for (left, right) in left.chunks_mut(chunk).zip(right.chunks_mut(chunk)) {
            render(runtime, left, right, 0.8, 0.3, 0.7);
        }
    }

    fn energy(left: &[f32], right: &[f32], range: std::ops::Range<usize>) -> f64 {
        left[range.clone()]
            .iter()
            .chain(&right[range])
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum()
    }

    #[test]
    fn both_topologies_keep_the_excited_side_louder_during_early_reflections() {
        for topology in [ReverbTopology::Plate, ReverbTopology::Hall] {
            let mut runtime = ReverbRuntime::new(&compiled(topology, 48_000.0, 100.0));
            let mut left = vec![0.0; 4_096];
            let mut right = vec![0.0; 4_096];
            left[0] = 1.0;
            render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);

            let left_energy = energy(&left, &right, 0..576);
            let right_energy = energy(&right, &right, 0..576);
            assert!(
                left_energy > right_energy * 1.2,
                "{topology:?} left={left_energy} right={right_energy}"
            );
        }
    }

    #[test]
    fn damping_keeps_the_high_frequency_decay_ratio_rate_independent() {
        let mut levels = Vec::new();
        for sample_rate in [48_000.0, 96_000.0] {
            let mut runtime =
                ReverbRuntime::new(&compiled(ReverbTopology::Plate, sample_rate, 100.0));
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let frames = (sample_rate * 0.4) as usize;
            let mut left = vec![0.0; frames];
            let mut right = vec![0.0; frames];
            left[0] = 1.0;
            render(&mut runtime, &mut left, &mut right, 0.8, 0.8, 1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let early = (sample_rate * 0.10) as usize..(sample_rate * 0.20) as usize;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let late = (sample_rate * 0.30) as usize..(sample_rate * 0.40) as usize;
            let early_energy = energy(&left, &right, early);
            let late_energy = energy(&left, &right, late);
            levels.push(10.0 * (late_energy / early_energy).log10());
        }
        assert!(
            (levels[0] - levels[1]).abs() < 1.5,
            "decay ratios {levels:?}"
        );
    }

    #[test]
    fn wet_low_cut_attenuates_a_forty_hertz_tone() {
        let mut levels = Vec::new();
        for low_cut_hz in [20.0, 100.0] {
            let mut runtime =
                ReverbRuntime::new(&compiled(ReverbTopology::Plate, 48_000.0, low_cut_hz));
            let mut left = vec![0.0; 96_000];
            let mut right = vec![0.0; 96_000];
            for (index, sample) in left[..48_000].iter_mut().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 40.0 * index as f32 / 48_000.0;
                *sample = phase.sin();
            }
            right[..48_000].copy_from_slice(&left[..48_000]);
            render(&mut runtime, &mut left, &mut right, 0.9, 0.3, 1.0);
            let tail = energy(&left, &right, 48_000..96_000);
            levels.push(tail);
        }
        assert!(levels[1] < levels[0] * 0.6, "low cut levels {levels:?}");
    }

    #[test]
    fn output_is_independent_of_process_chunking() {
        let compiled = compiled(ReverbTopology::Plate, 48_000.0, 100.0);
        let mut whole = ReverbRuntime::new(&compiled);
        let mut whole_left = vec![0.0; 2_048];
        let mut whole_right = vec![0.0; 2_048];
        whole_left[0] = 1.0;
        whole_right[3] = -0.5;
        render(&mut whole, &mut whole_left, &mut whole_right, 0.8, 0.3, 0.7);

        for chunk in [1, 17, 32, 256] {
            let mut split = ReverbRuntime::new(&compiled);
            let mut split_left = vec![0.0; 2_048];
            let mut split_right = vec![0.0; 2_048];
            split_left[0] = 1.0;
            split_right[3] = -0.5;
            render_chunked(&mut split, &mut split_left, &mut split_right, chunk);
            let mut maximum = (0.0_f32, 0_usize);
            for (index, (whole, split)) in whole_left
                .iter()
                .zip(&split_left)
                .chain(whole_right.iter().zip(&split_right))
                .enumerate()
            {
                let difference = (whole - split).abs();
                if difference > maximum.0 {
                    maximum = (difference, index);
                }
            }
            assert!(maximum.0 < 1.0e-6, "chunk {chunk} differs: {maximum:?}");
        }
    }

    #[test]
    fn reset_reproduces_the_same_output() {
        let compiled = compiled(ReverbTopology::Hall, 48_000.0, 100.0);
        let mut runtime = ReverbRuntime::new(&compiled);
        let mut first_left = vec![0.0; 1_024];
        let mut first_right = vec![0.0; 1_024];
        first_left[0] = 1.0;
        render(
            &mut runtime,
            &mut first_left,
            &mut first_right,
            0.8,
            0.3,
            1.0,
        );
        runtime.reset();
        let mut second_left = vec![0.0; 1_024];
        let mut second_right = vec![0.0; 1_024];
        second_left[0] = 1.0;
        render(
            &mut runtime,
            &mut second_left,
            &mut second_right,
            0.8,
            0.3,
            1.0,
        );
        assert_eq!(first_left, second_left);
        assert_eq!(first_right, second_right);
    }

    #[test]
    fn modulated_read_uses_cubic_interpolation() {
        let mut line = DelayLine::with_extra_capacity(16, 4.0);
        for (index, value) in line.buffer.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            {
                *value = index as f32;
            }
        }
        let length = line.buffer.len();
        let expected = cubic_interpolate(
            line.buffer[(length - 4) % length],
            line.buffer[length - 3],
            line.buffer[length - 2],
            line.buffer[length - 1],
            0.5,
        );
        let actual = line.read_modulated(2.5).expect("modulated read");
        assert!((actual - expected).abs() < 1.0e-6);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime = ReverbRuntime::new(&compiled(ReverbTopology::Plate, 48_000.0, 100.0));
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);
        let allocations = crate::test_allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);
        });
        assert_eq!(allocations, 0);
    }
}
