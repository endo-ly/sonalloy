use std::sync::Arc;

use crate::audio::{MipReadRegion, PreparedAudioChannels, PreparedAudioSource};
use crate::ir::{CompiledGranular, GRANULAR_GRAIN_POOL_LIMIT};
use crate::process::ProcessError;
use sonalloy_schema::definition::GranularWindow;
use sonalloy_schema::parameter::generator::{
    GRAIN_DENSITY, GRAIN_PAN_SPREAD, GRAIN_PITCH, GRAIN_RANDOMNESS, GRAIN_SIZE, GRANULAR_POSITION,
};

use super::super::dsp::one_pole;
use super::super::mix::{constant_power_pan, stereo_combined_pan};
use super::super::modulation::{LayerGeneratorTargetSpan, ValueSpan};
use super::super::random::{bipolar_f32, splitmix64_finalizer};
use super::{ensure_finite, playback_ratio, validate_generator_span};

const POSITION_STREAM: u64 = 0x706f_7369_7469_6f6e;
const PAN_STREAM: u64 = 0x7061_6e00_0000_0001;
const GRANULAR_STEAL_RESERVE: usize = 8;
const GRANULAR_POOL_CAPACITY: usize = GRANULAR_GRAIN_POOL_LIMIT + GRANULAR_STEAL_RESERVE;
const GRANULAR_STEAL_FADE_SECONDS: f64 = 0.004;
const NORMALIZATION_SECONDS: f64 = 0.020;
const GAUSSIAN_SIGMA: f64 = 0.4;

#[derive(Debug, Clone, Copy)]
struct GrainState {
    active: bool,
    source_position: f64,
    source_increment: f64,
    age_frames: f64,
    length_frames: usize,
    pan: f32,
    left_gain: f32,
    right_gain: f32,
    steal_fade_remaining: u16,
    steal_fade_total: u16,
}

impl GrainState {
    const fn inactive() -> Self {
        Self {
            active: false,
            source_position: 0.0,
            source_increment: 0.0,
            age_frames: 0.0,
            length_frames: 0,
            pan: 0.0,
            left_gain: 0.0,
            right_gain: 0.0,
            steal_fade_remaining: 0,
            steal_fade_total: 0,
        }
    }

    fn is_fading(&self) -> bool {
        self.steal_fade_remaining > 0
    }
}

/// Runtime state for one prepared Granular Generator.
pub(crate) struct GranularRuntime {
    source: Option<Arc<PreparedAudioSource>>,
    root_note: u8,
    start_frame: usize,
    end_frame: usize,
    seed: u64,
    layer_hash: u64,
    active_limit: usize,
    window: GranularWindow,
    grains: [GrainState; GRANULAR_POOL_CAPACITY],
    note_id: u64,
    grain_serial: u64,
    scheduler_phase: f64,
    smoothed_normalization: f32,
    normalization_initialized: bool,
    normalization_alpha: f32,
    steal_fade_frames: u16,
}

impl GranularRuntime {
    pub(super) fn new(compiled: &CompiledGranular, sample_rate: f64) -> Result<Self, ProcessError> {
        if !(1..=GRANULAR_GRAIN_POOL_LIMIT).contains(&compiled.grain_pool_limit)
            || (compiled.source.is_some() && compiled.start_frame >= compiled.end_frame)
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
        {
            return Err(ProcessError::invalid_state());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let steal_fade_frames = (GRANULAR_STEAL_FADE_SECONDS * sample_rate)
            .round()
            .clamp(16.0, 256.0) as u16;
        #[allow(clippy::cast_possible_truncation)]
        let normalization_alpha =
            (1.0 - (-1.0 / (NORMALIZATION_SECONDS * sample_rate)).exp()) as f32;
        Ok(Self {
            source: compiled.source.clone(),
            root_note: compiled.root_note,
            start_frame: compiled.start_frame,
            end_frame: compiled.end_frame,
            seed: compiled.seed,
            layer_hash: compiled.layer_hash,
            active_limit: compiled.grain_pool_limit,
            window: compiled.window,
            grains: [GrainState::inactive(); GRANULAR_POOL_CAPACITY],
            note_id: 0,
            grain_serial: 0,
            scheduler_phase: 0.0,
            smoothed_normalization: 0.0,
            normalization_initialized: false,
            normalization_alpha,
            steal_fade_frames,
        })
    }

    pub(super) fn start(&mut self, note_id: u64) -> Result<(), ProcessError> {
        if self.source.is_none() || self.end_frame - self.start_frame < 2 {
            return Err(ProcessError::invalid_state());
        }
        self.note_id = note_id;
        self.grain_serial = 0;
        self.scheduler_phase = 1.0;
        self.grains.fill(GrainState::inactive());
        self.smoothed_normalization = 0.0;
        self.normalization_initialized = false;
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
        let LayerGeneratorTargetSpan::Granular {
            position,
            grain_size,
            density,
            pitch,
            randomness,
            pan_spread,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        if frames == 0 {
            return Ok(());
        }
        if mono.len() < frames
            || left.len() < frames
            || right.len() < frames
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
        {
            return Err(ProcessError::invalid_state());
        }
        validate_generator_span(position, GRANULAR_POSITION)?;
        validate_generator_span(grain_size, GRAIN_SIZE)?;
        validate_generator_span(density, GRAIN_DENSITY)?;
        validate_generator_span(pitch, GRAIN_PITCH)?;
        validate_generator_span(randomness, GRAIN_RANDOMNESS)?;
        validate_generator_span(pan_spread, GRAIN_PAN_SPREAD)?;
        if self.source.is_none() || self.end_frame - self.start_frame < 2 {
            return Err(ProcessError::invalid_state());
        }
        if !tuning_start.is_finite() || !tuning_end.is_finite() {
            return Err(ProcessError::invalid_state());
        }
        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        mono[..frames].fill(0.0);

        for frame in 0..frames {
            let current_density = density.value_at(frame, frames);
            let current_size = grain_size.value_at(frame, frames);
            self.update_normalization_target(current_size, current_density);
            let step = (f64::from(current_density) / sample_rate).clamp(0.0, 1.0);
            self.scheduler_phase += step;
            while self.scheduler_phase >= 1.0 {
                self.scheduler_phase -= 1.0;
                let subsample_offset = self.scheduler_phase / step;
                self.spawn_grain(
                    frame,
                    frames,
                    subsample_offset,
                    note_number,
                    tuning_start,
                    tuning_end,
                    sample_rate,
                    position,
                    grain_size,
                    pitch,
                    randomness,
                    pan_spread,
                )?;
            }
            let (frame_left, frame_right) = self.render_frame()?;
            left[frame] = frame_left;
            right[frame] = frame_right;
            mono[frame] = f32::midpoint(frame_left, frame_right);
        }
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])?;
        ensure_finite(&mono[..frames])
    }

    #[allow(clippy::cast_possible_truncation)]
    fn update_normalization_target(&mut self, grain_size_seconds: f32, density: f32) {
        let expected_overlap =
            f64::from(density) * f64::from(grain_size_seconds) * window_power_constant(self.window);
        let target = (1.0 / expected_overlap.max(1.0).sqrt()) as f32;
        if self.normalization_initialized {
            self.smoothed_normalization = one_pole(
                self.smoothed_normalization,
                target,
                self.normalization_alpha,
            );
        } else {
            self.smoothed_normalization = target;
            self.normalization_initialized = true;
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::too_many_arguments
    )]
    fn spawn_grain(
        &mut self,
        frame: usize,
        frames: usize,
        subsample_offset: f64,
        note_number: u8,
        tuning_start: f32,
        tuning_end: f32,
        sample_rate: f64,
        position: &ValueSpan,
        grain_size: &ValueSpan,
        pitch: &ValueSpan,
        randomness: &ValueSpan,
        pan_spread: &ValueSpan,
    ) -> Result<(), ProcessError> {
        let grain_serial = self.grain_serial;
        self.grain_serial = self.grain_serial.wrapping_add(1);
        let source_length = self.end_frame.saturating_sub(self.start_frame);
        if source_length < 2 {
            return Err(ProcessError::invalid_state());
        }
        let position = position.value_at(frame, frames);
        let grain_size = grain_size.value_at(frame, frames);
        let grain_pitch = pitch.value_at(frame, frames);
        let randomness = randomness.value_at(frame, frames);
        let pan_spread = pan_spread.value_at(frame, frames);
        let tuning = tuning_start + (tuning_end - tuning_start) * frame_ratio(frame, frames);
        let note_ratio = playback_ratio(
            note_number,
            self.root_note,
            crate::ir::cents_to_ratio(tuning + grain_pitch),
        );
        if !note_ratio.is_finite() || note_ratio <= 0.0 {
            return Err(ProcessError::InvalidFrequency);
        }
        let requested_length = rounded_frame_count(f64::from(grain_size) * sample_rate).max(1);
        let source_increment = note_ratio;
        let available_source_span = source_length.saturating_sub(1) as f64;
        let maximum_length = (available_source_span / source_increment).floor() as usize + 1;
        let length_frames = requested_length.min(maximum_length.max(1));
        let maximum_start = self.end_frame as f64
            - 1.0
            - source_increment * (length_frames.saturating_sub(1) as f64);
        let maximum_start = maximum_start.max(self.start_frame as f64);
        let random_position = f64::from(bipolar_f32(random_value(
            self.seed,
            self.layer_hash,
            self.note_id,
            grain_serial,
            POSITION_STREAM,
        )));
        let normalized_position =
            fold_unit(f64::from(position) + random_position * f64::from(randomness));
        let source_position = self.start_frame as f64
            + (maximum_start - self.start_frame as f64) * normalized_position;
        let pan = bipolar_f32(random_value(
            self.seed,
            self.layer_hash,
            self.note_id,
            grain_serial,
            PAN_STREAM,
        )) * pan_spread;
        let (left_gain, right_gain) = constant_power_pan(pan);
        self.reserve_grain_slot()?;
        let slot = self
            .grains
            .iter()
            .position(|grain| !grain.active)
            .ok_or_else(ProcessError::invalid_state)?;
        let grain = self
            .grains
            .get_mut(slot)
            .ok_or_else(ProcessError::invalid_state)?;
        grain.active = true;
        grain.source_position = source_position + source_increment * subsample_offset;
        grain.source_increment = source_increment;
        grain.age_frames = subsample_offset;
        grain.length_frames = length_frames;
        grain.pan = pan;
        grain.left_gain = left_gain;
        grain.right_gain = right_gain;
        grain.steal_fade_remaining = 0;
        grain.steal_fade_total = 0;
        Ok(())
    }

    fn reserve_grain_slot(&mut self) -> Result<(), ProcessError> {
        let active = self
            .grains
            .iter()
            .filter(|grain| grain.active && !grain.is_fading())
            .count();
        if active >= self.active_limit {
            let victim = self
                .grains
                .iter_mut()
                .filter(|grain| grain.active && !grain.is_fading())
                .max_by(|left, right| left.age_frames.total_cmp(&right.age_frames))
                .ok_or_else(ProcessError::invalid_state)?;
            victim.steal_fade_total = self.steal_fade_frames;
            victim.steal_fade_remaining = self.steal_fade_frames;
        }
        if self.grains.iter().any(|grain| !grain.active) {
            return Ok(());
        }
        let victim = self
            .grains
            .iter_mut()
            .filter(|grain| grain.active && grain.is_fading())
            .min_by_key(|grain| grain.steal_fade_remaining)
            .ok_or_else(ProcessError::invalid_state)?;
        *victim = GrainState::inactive();
        Ok(())
    }

    fn render_frame(&mut self) -> Result<(f32, f32), ProcessError> {
        let normalization = self.effective_normalization();
        let (start_frame, end_frame) = (self.start_frame, self.end_frame);
        let Self {
            source,
            window,
            grains,
            ..
        } = self;
        let source = source.as_ref().ok_or_else(ProcessError::invalid_state)?;
        let stereo = matches!(
            source.audio().channels,
            PreparedAudioChannels::Stereo { .. }
        );
        let mut left = 0.0;
        let mut right = 0.0;
        for grain in grains.iter_mut() {
            if !grain.active {
                continue;
            }
            #[allow(clippy::cast_precision_loss)]
            let length_frames = grain.length_frames as f64;
            let position = (grain.age_frames / length_frames).clamp(0.0, 1.0);
            #[allow(clippy::cast_possible_truncation)]
            let window = evaluate_window(*window, position) as f32;
            let fade = if grain.is_fading() {
                f32::from(grain.steal_fade_remaining) / f32::from(grain.steal_fade_total)
            } else {
                1.0
            };
            let (left_source, right_source) = source.read_frame(
                grain.source_position,
                grain.source_increment,
                MipReadRegion::new(start_frame, end_frame, false),
            );
            let (grain_left, grain_right) = if stereo {
                let (left_gain, right_gain) = stereo_combined_pan(grain.pan).apply(1.0, 1.0);
                (left_source * left_gain, right_source * right_gain)
            } else {
                (
                    left_source * grain.left_gain,
                    left_source * grain.right_gain,
                )
            };
            let gain = window * normalization * fade;
            left += grain_left * gain;
            right += grain_right * gain;
            grain.source_position += grain.source_increment;
            grain.age_frames += 1.0;
            if grain.is_fading() {
                grain.steal_fade_remaining -= 1;
                if grain.steal_fade_remaining == 0 {
                    *grain = GrainState::inactive();
                    continue;
                }
            }
            if grain.age_frames >= length_frames {
                *grain = GrainState::inactive();
            }
        }
        if left.is_finite() && right.is_finite() {
            Ok((left, right))
        } else {
            Err(ProcessError::invalid_state())
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn effective_normalization(&self) -> f32 {
        let instant_power: f32 = self
            .grains
            .iter()
            .filter(|grain| grain.active && grain.length_frames > 0)
            .map(|grain| {
                let position = (grain.age_frames / grain.length_frames as f64).clamp(0.0, 1.0);
                let window = evaluate_window(self.window, position) as f32;
                window * window
            })
            .sum();
        let ceiling = 2.0 / instant_power.max(1.0).sqrt();
        self.smoothed_normalization.min(ceiling)
    }

    pub(super) fn reset(&mut self) {
        self.grains.fill(GrainState::inactive());
        self.note_id = 0;
        self.grain_serial = 0;
        self.scheduler_phase = 0.0;
        self.smoothed_normalization = 0.0;
        self.normalization_initialized = false;
    }
}

/// Evaluate the grain amplitude window at normalized position `position`.
fn evaluate_window(window: GranularWindow, position: f64) -> f64 {
    match window {
        GranularWindow::Hann => 0.5 * (1.0 - (std::f64::consts::TAU * position).cos()),
        GranularWindow::Tukey => {
            if position < 0.25 {
                0.5 * (1.0 - (2.0 * std::f64::consts::TAU * position).cos())
            } else if position > 0.75 {
                0.5 * (1.0 - (2.0 * std::f64::consts::TAU * (1.0 - position)).cos())
            } else {
                1.0
            }
        }
        GranularWindow::Gaussian => {
            let peak = gaussian_window(0.5);
            (gaussian_window(position) - gaussian_floor()) / (peak - gaussian_floor())
        }
    }
}

fn window_power_constant(window: GranularWindow) -> f64 {
    match window {
        GranularWindow::Hann => 0.375,
        GranularWindow::Tukey => 0.6875,
        GranularWindow::Gaussian => 0.3821,
    }
}

fn gaussian_window(position: f64) -> f64 {
    let normalized = (position - 0.5) / GAUSSIAN_SIGMA;
    (-0.5 * normalized * normalized).exp()
}

fn gaussian_floor() -> f64 {
    (-0.5 * (0.5 / GAUSSIAN_SIGMA) * (0.5 / GAUSSIAN_SIGMA)).exp()
}

fn fold_unit(value: f64) -> f64 {
    let wrapped = value.rem_euclid(2.0);
    if wrapped > 1.0 {
        2.0 - wrapped
    } else {
        wrapped
    }
}

fn random_value(seed: u64, layer_hash: u64, note_id: u64, serial: u64, stream: u64) -> u64 {
    splitmix64_finalizer(
        seed ^ layer_hash.rotate_left(17)
            ^ note_id.rotate_left(31)
            ^ serial.rotate_left(47)
            ^ stream,
    )
}

fn frame_ratio(frame: usize, frames: usize) -> f32 {
    if frames == 0 {
        0.0
    } else {
        #[allow(clippy::cast_precision_loss)]
        {
            frame as f32 / frames as f32
        }
    }
}

fn rounded_frame_count(seconds: f64) -> usize {
    if !seconds.is_finite() || seconds <= 0.0 {
        1
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            seconds.round() as usize
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{GRANULAR_POOL_CAPACITY, GranularRuntime, evaluate_window, fold_unit};
    use crate::audio::SampleMetadata;
    use crate::audio::{
        PreparedAudio, PreparedAudioChannels, PreparedAudioMipmaps, PreparedAudioSource,
    };
    use crate::ir::GRANULAR_GRAIN_POOL_LIMIT;
    use crate::ir::{CompiledGranular, CompiledGranularParameters};
    use crate::modulation::{LayerGeneratorTargetSpan, ValueSpan};
    use sonalloy_schema::definition::GranularWindow;

    fn source(values: &[f32]) -> Arc<PreparedAudio> {
        Arc::new(PreparedAudio::new(
            48_000.0,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 1,
                bits_per_sample: Some(16),
                source_frames: values.len(),
            },
            PreparedAudioChannels::Mono {
                samples: Arc::from(values.to_vec()),
            },
        ))
    }

    fn compiled_with_source(source: Arc<PreparedAudio>) -> CompiledGranular {
        let position = sonalloy_schema::parameter::ParameterHandle::new(0);
        let end_frame = source.frames;
        let mipmaps = Arc::new(PreparedAudioMipmaps::new(&source));
        let source = Arc::new(PreparedAudioSource::new(source, mipmaps));
        CompiledGranular {
            source: Some(source),
            asset_path: "test.wav".to_owned(),
            asset_sha256_specified: false,
            root_note: 60,
            start_frame: 0,
            end_frame,
            parameters: CompiledGranularParameters {
                position,
                grain_size: position,
                density: position,
                pitch: position,
                randomness: position,
                pan_spread: position,
            },
            window: GranularWindow::Hann,
            seed: 1,
            layer_hash: 2,
            grain_pool_limit: GRANULAR_GRAIN_POOL_LIMIT,
        }
    }

    fn compiled() -> CompiledGranular {
        compiled_with_source(source(
            &(0..1024)
                .map(|value| f32::from(u16::try_from(value).expect("fixture value fits")) / 1024.0)
                .collect::<Vec<_>>(),
        ))
    }

    fn targets(position: f32) -> LayerGeneratorTargetSpan {
        LayerGeneratorTargetSpan::Granular {
            position: ValueSpan::linear(position, position),
            grain_size: ValueSpan::linear(0.05, 0.05),
            density: ValueSpan::linear(20.0, 20.0),
            pitch: ValueSpan::linear(0.0, 0.0),
            randomness: ValueSpan::linear(0.0, 0.0),
            pan_spread: ValueSpan::linear(0.0, 0.0),
        }
    }

    fn render(
        runtime: &mut GranularRuntime,
        frames: usize,
        targets: &LayerGeneratorTargetSpan,
    ) -> (Vec<f32>, Vec<f32>) {
        let mut mono = vec![0.0; frames];
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        runtime
            .render(
                frames, 60, 0.0, 0.0, 48_000.0, targets, &mut mono, &mut left, &mut right,
            )
            .expect("granular render");
        (left, right)
    }

    #[test]
    fn reflection_folds_out_of_range_positions() {
        assert!((fold_unit(-0.25) - 0.25).abs() < 1.0e-12);
        assert!((fold_unit(1.25) - 0.75).abs() < 1.0e-12);
        assert!((fold_unit(2.25) - 0.25).abs() < 1.0e-12);
    }

    #[test]
    fn window_shapes_start_and_end_at_zero() {
        for window in [
            GranularWindow::Hann,
            GranularWindow::Tukey,
            GranularWindow::Gaussian,
        ] {
            assert!(evaluate_window(window, 0.0).abs() < 1.0e-9);
            assert!(evaluate_window(window, 1.0).abs() < 1.0e-9);
            assert!(evaluate_window(window, 0.5) > 0.9);
        }
    }

    #[test]
    fn granular_runtime_keeps_a_fixed_pool_and_emits_finite_audio() {
        let definition = compiled();
        let mut runtime = GranularRuntime::new(&definition, 48_000.0).expect("runtime prepares");
        assert_eq!(runtime.grains.len(), GRANULAR_POOL_CAPACITY);
        runtime.start(9).expect("runtime starts");
        let (left, right) = render(&mut runtime, 257, &targets(0.0));
        assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));
        assert!(left.iter().any(|sample| sample.abs() > 0.0));
    }

    #[test]
    fn pool_exhaustion_steals_the_oldest_grain_with_a_short_fade() {
        let definition = compiled_with_source(source(&vec![0.5; 96_000]));
        let mut runtime = GranularRuntime::new(&definition, 48_000.0).expect("runtime prepares");
        runtime.start(9).expect("runtime starts");
        let position = ValueSpan::linear(0.5, 0.5);
        let grain_size = ValueSpan::linear(0.5, 0.5);
        let pitch = ValueSpan::linear(0.0, 0.0);
        let randomness = ValueSpan::linear(0.0, 0.0);
        let pan_spread = ValueSpan::linear(0.0, 0.0);
        for _ in 0..80 {
            runtime
                .spawn_grain(
                    0,
                    1,
                    0.0,
                    60,
                    0.0,
                    0.0,
                    48_000.0,
                    &position,
                    &grain_size,
                    &pitch,
                    &randomness,
                    &pan_spread,
                )
                .expect("grain spawn");
        }
        let active = runtime.grains.iter().filter(|grain| grain.active).count();
        assert!(active <= GRANULAR_POOL_CAPACITY);
        assert!(
            runtime
                .grains
                .iter()
                .any(|grain| grain.is_fading() && grain.steal_fade_total >= 16)
        );
        let (left, _) = render(&mut runtime, 128, &targets(0.5));
        assert!(left.iter().all(|sample| sample.is_finite()));
        assert!(
            left.windows(2)
                .all(|samples| (samples[1] - samples[0]).abs() < 0.5)
        );
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn granular_render_is_block_partition_invariant() {
        let definition = compiled_with_source(source(
            &(0..4_096)
                .map(|index| {
                    let phase = std::f32::consts::TAU * 220.0 * index as f32 / 48_000.0;
                    phase.sin()
                })
                .collect::<Vec<_>>(),
        ));
        let targets = LayerGeneratorTargetSpan::Granular {
            position: ValueSpan::linear(0.5, 0.5),
            grain_size: ValueSpan::linear(0.08, 0.08),
            density: ValueSpan::linear(48.0, 48.0),
            pitch: ValueSpan::linear(0.0, 0.0),
            randomness: ValueSpan::linear(0.5, 0.5),
            pan_spread: ValueSpan::linear(1.0, 1.0),
        };
        let frames = 4_096;
        let mut whole = GranularRuntime::new(&definition, 48_000.0).expect("runtime");
        whole.start(5).expect("start");
        let (whole_left, whole_right) = render(&mut whole, frames, &targets);

        let mut split = GranularRuntime::new(&definition, 48_000.0).expect("runtime");
        split.start(5).expect("start");
        let mut split_left = vec![0.0; frames];
        let mut split_right = vec![0.0; frames];
        let mut mono = vec![0.0; 257];
        let mut offset = 0;
        for length in [1_usize, 16, 17, 32, 256] {
            let mut left = vec![0.0; length];
            let mut right = vec![0.0; length];
            split
                .render(
                    length,
                    60,
                    0.0,
                    0.0,
                    48_000.0,
                    &targets,
                    &mut mono[..length],
                    &mut left,
                    &mut right,
                )
                .expect("split render");
            split_left[offset..offset + length].copy_from_slice(&left);
            split_right[offset..offset + length].copy_from_slice(&right);
            offset += length;
        }
        while offset < frames {
            let length = 257.min(frames - offset);
            let mut left = vec![0.0; length];
            let mut right = vec![0.0; length];
            split
                .render(
                    length,
                    60,
                    0.0,
                    0.0,
                    48_000.0,
                    &targets,
                    &mut mono[..length],
                    &mut left,
                    &mut right,
                )
                .expect("split render");
            split_left[offset..offset + length].copy_from_slice(&left);
            split_right[offset..offset + length].copy_from_slice(&right);
            offset += length;
        }
        assert_eq!(whole_left, split_left);
        assert_eq!(whole_right, split_right);
    }

    #[test]
    fn granular_runtime_process_path_does_not_allocate() {
        let definition = compiled();
        let mut runtime = GranularRuntime::new(&definition, 48_000.0).expect("runtime prepares");
        runtime.start(9).expect("runtime starts");
        let targets = LayerGeneratorTargetSpan::Granular {
            position: ValueSpan::linear(0.5, 0.5),
            grain_size: ValueSpan::linear(0.05, 0.05),
            density: ValueSpan::linear(100.0, 100.0),
            pitch: ValueSpan::linear(0.0, 0.0),
            randomness: ValueSpan::linear(1.0, 1.0),
            pan_spread: ValueSpan::linear(1.0, 1.0),
        };
        let mut mono = vec![0.0; 128];
        let mut left = vec![0.0; 128];
        let mut right = vec![0.0; 128];
        let allocations = crate::test_allocator::count_allocations(|| {
            for _ in 0..32 {
                runtime
                    .render(
                        128, 60, 0.0, 0.0, 48_000.0, &targets, &mut mono, &mut left, &mut right,
                    )
                    .expect("granular render");
            }
        });
        assert_eq!(allocations, 0);
    }
}
