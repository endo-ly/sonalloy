use std::sync::Arc;

use crate::asset::{AudioChannel, PreparedAudio, PreparedAudioMipmaps};
use crate::compiler::{
    CompiledSample, CompiledSampleDirection, CompiledSampleLoop, CompiledSampleTime,
    CompiledSampleZone, CompiledStretchLatency, CompiledStretchPresetLatency, cents_to_ratio,
    stretch_backend_preset,
};
use crate::definition::{SampleStretchOptions, SampleStretchPreset};
use crate::process::{ProcessError, ProcessSpec, ProcessorFailureKind};
use sonalloy_dsp_sys::DspStretch;

use super::smoothing::rounded_frame_count;

const END_FADE_SECONDS: f64 = 0.005;
const MAX_STRETCH_PLAYBACK_RATE: f64 = 4.0;
const STRETCH_PRESETS: [SampleStretchPreset; 3] = [
    SampleStretchPreset::Default,
    SampleStretchPreset::Percussive,
    SampleStretchPreset::Pad,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StretchLifecycle {
    Idle,
    Processing,
    Flushing,
    Finished,
}

/// Stretch backends and their fixed input/output buffers for one voice layer.
struct StretchBackend {
    backends: [Option<DspStretch>; 3],
    preset: usize,
    input_left: Vec<f32>,
    input_right: Vec<f32>,
    flush_left: Vec<f32>,
    flush_right: Vec<f32>,
}

impl StretchBackend {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn prepare(
        latency: CompiledStretchLatency,
        spec: ProcessSpec,
    ) -> Result<Option<Self>, ProcessError> {
        let maximum_input_latency = latency.max_input_frames();
        let maximum_output_latency = latency.max_output_frames();
        let pre_roll = (maximum_input_latency as f64
            + MAX_STRETCH_PLAYBACK_RATE * maximum_output_latency as f64)
            .ceil() as usize;
        let max_input_frames = spec.max_block_size.saturating_mul(4).max(pre_roll);
        let max_output_frames = spec.max_block_size.max(maximum_output_latency);
        let mut backends = [None, None, None];
        for preset in STRETCH_PRESETS {
            let Some(_) = latency.for_preset(preset) else {
                continue;
            };
            let mut backend = DspStretch::new().map_err(ProcessError::from_stretch_error)?;
            backend
                .prepare(
                    2,
                    spec.sample_rate,
                    stretch_backend_preset(preset),
                    max_input_frames,
                    max_output_frames,
                )
                .map_err(ProcessError::from_stretch_error)?;
            backends[preset.index()] = Some(backend);
        }
        if backends.iter().all(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(Self {
            backends,
            preset: 0,
            input_left: vec![0.0; max_input_frames],
            input_right: vec![0.0; max_input_frames],
            flush_left: vec![0.0; maximum_output_latency],
            flush_right: vec![0.0; maximum_output_latency],
        }))
    }

    fn select(&mut self, preset: usize) {
        self.preset = preset;
    }

    fn reset(&mut self) -> Result<(), ProcessError> {
        for backend in self.backends.iter_mut().flatten() {
            backend.reset().map_err(ProcessError::from_stretch_error)?;
        }
        Ok(())
    }

    fn output_seek_length(&mut self, playback_rate: f32) -> Result<usize, ProcessError> {
        self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?
            .output_seek_length(playback_rate)
            .map_err(ProcessError::from_stretch_error)
    }

    fn seek(&mut self, frames: usize) -> Result<(), ProcessError> {
        let backend = self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?;
        let input: [&[f32]; 2] = [&self.input_left[..frames], &self.input_right[..frames]];
        backend
            .output_seek(&input)
            .map_err(ProcessError::from_stretch_error)
    }

    fn set_formant(&mut self, options: SampleStretchOptions) -> Result<(), ProcessError> {
        self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?
            .set_formant_semitones(options.formant_semitones, options.formant_compensate_pitch)
            .map_err(ProcessError::from_stretch_error)?;
        self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?
            .set_formant_base(options.formant_base_hz)
            .map_err(ProcessError::from_stretch_error)
    }

    fn set_transpose(
        &mut self,
        semitones: f32,
        tonality_limit_hz: f32,
    ) -> Result<(), ProcessError> {
        let multiplier = cents_to_ratio(semitones * 100.0);
        self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?
            .set_transpose_factor(multiplier, tonality_limit_hz)
            .map_err(ProcessError::from_stretch_error)
    }

    fn process(
        &mut self,
        input_frames: usize,
        output_left: &mut [f32],
        output_right: &mut [f32],
    ) -> Result<(), ProcessError> {
        let backend = self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?;
        let input: [&[f32]; 2] = [
            &self.input_left[..input_frames],
            &self.input_right[..input_frames],
        ];
        let mut output: [&mut [f32]; 2] = [output_left, output_right];
        backend
            .process(&input, &mut output)
            .map_err(ProcessError::from_stretch_error)
    }

    fn process_input_only(&mut self, input_frames: usize) -> Result<(), ProcessError> {
        let backend = self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?;
        let input: [&[f32]; 2] = [
            &self.input_left[..input_frames],
            &self.input_right[..input_frames],
        ];
        let mut output: [&mut [f32]; 2] = [&mut [], &mut []];
        backend
            .process(&input, &mut output)
            .map_err(ProcessError::from_stretch_error)
    }

    fn flush(&mut self, playback_rate: f32) -> Result<(), ProcessError> {
        let backend = self.backends[self.preset]
            .as_mut()
            .ok_or_else(invalid_state)?;
        let mut output: [&mut [f32]; 2] = [&mut self.flush_left, &mut self.flush_right];
        backend
            .flush(&mut output, playback_rate)
            .map_err(ProcessError::from_stretch_error)
    }
}

/// Sample playback state owned by a voice layer.
pub(crate) struct SampleRuntime {
    source: Option<Arc<PreparedAudio>>,
    mipmaps: Option<Arc<PreparedAudioMipmaps>>,
    root_note: u8,
    pitch_tracking: bool,
    gain_linear: f32,
    position: f64,
    direction: CompiledSampleDirection,
    start_frame: usize,
    end_frame: usize,
    loop_region: Option<CompiledSampleLoop>,
    time: CompiledSampleTime,
    stretch: Option<StretchBackend>,
    preset_latency: [Option<CompiledStretchPresetLatency>; 3],
    stretch_input_fraction: f64,
    stretch_input_latency_frames: usize,
    stretch_latency_frames: usize,
    stretch_interval_frames: usize,
    stretch_interval_phase: Option<usize>,
    stretch_source_remaining: usize,
    stretch_end_input_remaining: usize,
    stretch_lifecycle: StretchLifecycle,
    stretch_flush_position: usize,
    stretch_flush_frames: usize,
    last_playback_rate: f32,
    end_fade_frames: usize,
    finished: bool,
}

impl SampleRuntime {
    pub(crate) fn new() -> Self {
        Self {
            source: None,
            mipmaps: None,
            root_note: 60,
            pitch_tracking: true,
            gain_linear: 1.0,
            position: 0.0,
            direction: CompiledSampleDirection::Forward,
            start_frame: 0,
            end_frame: 0,
            loop_region: None,
            time: CompiledSampleTime::Resample,
            stretch: None,
            preset_latency: [None, None, None],
            stretch_input_fraction: 0.0,
            stretch_input_latency_frames: 0,
            stretch_latency_frames: 0,
            stretch_interval_frames: 1,
            stretch_interval_phase: None,
            stretch_source_remaining: 0,
            stretch_end_input_remaining: 0,
            stretch_lifecycle: StretchLifecycle::Idle,
            stretch_flush_position: 0,
            stretch_flush_frames: 0,
            last_playback_rate: 1.0,
            end_fade_frames: 1,
            finished: false,
        }
    }

    pub(crate) fn prepared(
        compiled: &CompiledSample,
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let Some(latency) = compiled.stretch_latency else {
            return Ok(Self::new());
        };
        let mut runtime = Self::new();
        for preset in STRETCH_PRESETS {
            if let Some(preset_latency) = latency.for_preset(preset) {
                runtime.preset_latency[preset.index()] = Some(preset_latency);
            }
        }
        runtime.stretch = StretchBackend::prepare(latency, spec)?;
        if let Some(stretch) = runtime.stretch.as_ref() {
            runtime.stretch_flush_frames = stretch.flush_left.len();
        }
        runtime.stretch_interval_frames = stretch_interval_frames(runtime.stretch.as_mut())?;
        Ok(runtime)
    }

    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn start(&mut self, zone: Option<&CompiledSampleZone>) -> Result<(), ProcessError> {
        let Some(zone) = zone else {
            self.reset()?;
            self.finished = true;
            return Ok(());
        };
        let Some(source) = zone.source.as_ref() else {
            self.reset()?;
            self.finished = true;
            return Ok(());
        };
        let Some(mipmaps) = zone.mipmaps.as_ref() else {
            return Err(invalid_state());
        };
        self.source = Some(Arc::clone(source));
        self.mipmaps = Some(Arc::clone(mipmaps));
        self.root_note = zone.root_note;
        self.pitch_tracking = zone.pitch_tracking;
        self.gain_linear = zone.gain_linear;
        self.direction = zone.playback.direction;
        self.start_frame = zone.playback.start_frame;
        self.end_frame = zone.playback.end_frame;
        self.loop_region = zone.playback.loop_region;
        self.time = zone.playback.time;
        let active_preset = self
            .time
            .stretch_options()
            .map_or(0, |options| options.preset.index());
        if let Some(latency) = self.preset_latency[active_preset] {
            self.stretch_input_latency_frames = latency.input_frames;
            self.stretch_latency_frames = latency.output_frames;
        } else if self.time.uses_stretch() {
            return Err(invalid_state());
        }
        self.stretch_input_fraction = 0.0;
        self.stretch_interval_phase = None;
        self.stretch_source_remaining = self.end_frame.saturating_sub(self.start_frame);
        self.stretch_end_input_remaining = 0;
        self.stretch_lifecycle = StretchLifecycle::Idle;
        self.stretch_flush_position = 0;
        self.last_playback_rate = 1.0;
        if let Some(stretch) = self.stretch.as_mut() {
            stretch.select(active_preset);
            stretch.reset()?;
        }
        self.end_fade_frames = rounded_frame_count(source.sample_rate * END_FADE_SECONDS).max(1);
        self.position = match self.direction {
            CompiledSampleDirection::Forward => self.start_frame as f64,
            CompiledSampleDirection::Reverse => self.end_frame.saturating_sub(1) as f64,
        };
        self.finished = self.start_frame >= self.end_frame || source.frames == 0;
        Ok(())
    }

    pub(crate) fn reset(&mut self) -> Result<(), ProcessError> {
        if let Some(stretch) = self.stretch.as_mut() {
            stretch.reset()?;
        }
        self.source = None;
        self.mipmaps = None;
        self.root_note = 60;
        self.pitch_tracking = true;
        self.gain_linear = 1.0;
        self.position = 0.0;
        self.direction = CompiledSampleDirection::Forward;
        self.start_frame = 0;
        self.end_frame = 0;
        self.loop_region = None;
        self.time = CompiledSampleTime::Resample;
        self.stretch_input_fraction = 0.0;
        self.stretch_interval_phase = None;
        self.stretch_source_remaining = 0;
        self.stretch_end_input_remaining = 0;
        self.stretch_lifecycle = StretchLifecycle::Idle;
        self.stretch_flush_position = 0;
        self.last_playback_rate = 1.0;
        self.end_fade_frames = 1;
        self.finished = false;
        Ok(())
    }

    pub(crate) fn uses_stretch(&self) -> bool {
        self.time.uses_stretch()
    }

    pub(crate) fn active_intrinsic_latency_frames(&self) -> usize {
        if self.uses_stretch() {
            self.stretch_latency_frames
        } else {
            0
        }
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub(crate) fn render_stretched(
        &mut self,
        frames: usize,
        note_number: u8,
        tuning_start: f32,
        tuning_end: f32,
        tempo_bpm: f64,
        mono: &mut [f32],
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<bool, ProcessError> {
        let Some(source) = self.source.as_ref().map(Arc::clone) else {
            self.finished = true;
            return Ok(true);
        };
        if self.stretch.is_none() {
            return Err(invalid_state());
        }
        let duration_ratio = match self.time {
            CompiledSampleTime::FixedStretch { duration_ratio, .. } => duration_ratio,
            CompiledSampleTime::TempoSync { source_bpm, .. } => source_bpm / tempo_bpm,
            CompiledSampleTime::Resample => return Err(invalid_state()),
        };
        if !duration_ratio.is_finite() || !(0.5..=2.0).contains(&duration_ratio) {
            return Err(ProcessError::StretchRatioOutOfRange {
                ratio: duration_ratio,
            });
        }
        if !tuning_start.is_finite() || !tuning_end.is_finite() {
            return Err(non_finite());
        }
        if frames == 0 {
            return Ok(self.finished);
        }
        if self.stretch_lifecycle == StretchLifecycle::Idle {
            self.start_stretch(source.as_ref(), note_number, tuning_start, duration_ratio)?;
        }

        let mut output_offset = 0;
        while output_offset < frames && !self.finished {
            if self.loop_region.is_none()
                && self.stretch_source_remaining == 0
                && self.stretch_end_input_remaining == 0
            {
                self.flush_stretch()?;
                let available = self
                    .stretch_flush_frames
                    .saturating_sub(self.stretch_flush_position);
                if available == 0 {
                    self.finished = true;
                    break;
                }
                let copy_frames = available.min(frames - output_offset);
                let flush_end = self.stretch_flush_position + copy_frames;
                {
                    let stretch = self.stretch.as_ref().ok_or_else(invalid_state)?;
                    left[output_offset..output_offset + copy_frames].copy_from_slice(
                        &stretch.flush_left[self.stretch_flush_position..flush_end],
                    );
                    right[output_offset..output_offset + copy_frames].copy_from_slice(
                        &stretch.flush_right[self.stretch_flush_position..flush_end],
                    );
                }
                self.stretch_flush_position = flush_end;
                output_offset += copy_frames;
                if self.stretch_flush_position == self.stretch_flush_frames {
                    self.finished = true;
                    self.stretch_lifecycle = StretchLifecycle::Finished;
                }
                continue;
            }

            let available_input = if self.loop_region.is_some() {
                usize::MAX
            } else {
                self.stretch_source_remaining
                    .saturating_add(self.stretch_end_input_remaining)
            };
            if available_input == 0 {
                continue;
            }
            let mut process_frames = frames - output_offset;
            if self.loop_region.is_none() {
                process_frames = process_frames.min(max_output_for_input(
                    available_input,
                    duration_ratio,
                    self.stretch_input_fraction,
                ));
            }
            if process_frames == 0 {
                let input_frames = available_input.min(self.stretch_input_capacity()?);
                self.fill_stretch_input(source.as_ref(), input_frames, false)?;
                self.stretch_mut()?.process_input_only(input_frames)?;
                continue;
            }

            process_frames = process_frames.min(self.next_interval_boundary());
            if self.stretch_interval_phase.is_none() || self.stretch_interval_phase == Some(0) {
                let options = self.time.stretch_options().ok_or_else(invalid_state)?;
                let tuning = interpolate_tuning(tuning_start, tuning_end, output_offset, frames);
                let semitones =
                    pitch_semitones(note_number, tuning, self.root_note, self.pitch_tracking);
                self.stretch_mut()?
                    .set_transpose(semitones, options.tonality_limit_hz)?;
            }

            let desired_input =
                process_frames as f64 / duration_ratio + self.stretch_input_fraction;
            let input_frames = desired_input.floor() as usize;
            self.stretch_input_fraction = desired_input - input_frames as f64;
            self.fill_stretch_input(source.as_ref(), input_frames, false)?;
            let output_end = output_offset + process_frames;
            self.stretch_mut()?.process(
                input_frames,
                &mut left[output_offset..output_end],
                &mut right[output_offset..output_end],
            )?;
            self.advance_interval_phase(process_frames);
            output_offset = output_end;
        }

        left[output_offset..frames].fill(0.0);
        right[output_offset..frames].fill(0.0);
        for ((mono, left), right) in mono[..frames]
            .iter_mut()
            .zip(&left[..frames])
            .zip(&right[..frames])
        {
            *mono = f32::midpoint(*left, *right);
        }
        Ok(self.finished)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn start_stretch(
        &mut self,
        source: &PreparedAudio,
        note_number: u8,
        tuning_start: f32,
        duration_ratio: f64,
    ) -> Result<(), ProcessError> {
        let options = self.time.stretch_options().ok_or_else(invalid_state)?;
        let playback_rate = 1.0 / duration_ratio;
        let playback_rate_f32 = playback_rate as f32;
        let seek_length = self.stretch_mut()?.output_seek_length(playback_rate_f32)?;
        if seek_length == 0 || seek_length > self.stretch_input_capacity()? {
            return Err(invalid_state());
        }
        let semitones = pitch_semitones(
            note_number,
            tuning_start,
            self.root_note,
            self.pitch_tracking,
        );
        let stretch = self.stretch_mut()?;
        stretch.set_formant(options)?;
        stretch.set_transpose(semitones, options.tonality_limit_hz)?;
        self.fill_stretch_input(source, seek_length, true)?;
        self.stretch_mut()?.seek(seek_length)?;
        self.last_playback_rate = playback_rate_f32;
        self.stretch_input_fraction = 0.0;
        self.stretch_end_input_remaining = self
            .stretch_input_latency_frames
            .min(self.end_frame.saturating_sub(self.start_frame));
        self.stretch_interval_phase = None;
        self.stretch_lifecycle = StretchLifecycle::Processing;
        Ok(())
    }

    fn stretch_mut(&mut self) -> Result<&mut StretchBackend, ProcessError> {
        self.stretch.as_mut().ok_or_else(invalid_state)
    }

    fn stretch_input_capacity(&self) -> Result<usize, ProcessError> {
        self.stretch
            .as_ref()
            .map(|stretch| stretch.input_left.len())
            .ok_or_else(invalid_state)
    }

    fn fill_stretch_input(
        &mut self,
        source: &PreparedAudio,
        input_frames: usize,
        pad_silence: bool,
    ) -> Result<(), ProcessError> {
        if input_frames > self.stretch_input_capacity()? {
            return Err(invalid_state());
        }
        for frame in 0..input_frames {
            if self.loop_region.is_none() && self.stretch_source_remaining == 0 {
                if self.stretch_end_input_remaining > 0 {
                    self.stretch_end_input_remaining -= 1;
                } else if !pad_silence {
                    return Err(invalid_state());
                }
                let stretch = self.stretch_mut()?;
                stretch.input_left[frame] = 0.0;
                stretch.input_right[frame] = 0.0;
                continue;
            }
            let mipmaps = self.mipmaps.as_ref().ok_or_else(invalid_state)?;
            let mipmaps = Arc::clone(mipmaps);
            let current = read_frame(
                source,
                &mipmaps,
                self.position,
                self.start_frame,
                self.end_frame,
                1.0,
            );
            let current = self.crossfaded_frame(source, &mipmaps, current, 1.0);
            let stretch = self.stretch_mut()?;
            stretch.input_left[frame] = current.0;
            stretch.input_right[frame] = current.1;
            self.advance_stretch_input();
        }
        Ok(())
    }

    fn flush_stretch(&mut self) -> Result<(), ProcessError> {
        if matches!(
            self.stretch_lifecycle,
            StretchLifecycle::Flushing | StretchLifecycle::Finished
        ) {
            return Ok(());
        }
        let playback_rate = self.last_playback_rate;
        self.stretch_mut()?.flush(playback_rate)?;
        self.stretch_lifecycle = if self.stretch_flush_frames == 0 {
            StretchLifecycle::Finished
        } else {
            StretchLifecycle::Flushing
        };
        Ok(())
    }

    fn next_interval_boundary(&self) -> usize {
        match self.stretch_interval_phase {
            None | Some(0) => self.stretch_interval_frames,
            Some(phase) => self.stretch_interval_frames - phase,
        }
    }

    fn advance_interval_phase(&mut self, frames: usize) {
        self.stretch_interval_phase = Some(match self.stretch_interval_phase {
            None => frames % self.stretch_interval_frames,
            Some(phase) => (phase + frames) % self.stretch_interval_frames,
        });
    }

    #[allow(clippy::cast_precision_loss)]
    fn advance_stretch_input(&mut self) {
        let next_position = self.position + 1.0;
        if let Some(loop_region) = self.loop_region {
            let loop_length = (loop_region.end_frame - loop_region.start_frame) as f64;
            self.position = if next_position >= loop_region.end_frame as f64 {
                loop_region.start_frame as f64
                    + (next_position - loop_region.end_frame as f64).rem_euclid(loop_length)
            } else {
                next_position
            };
            return;
        }
        self.stretch_source_remaining = self.stretch_source_remaining.saturating_sub(1);
        self.position = next_position;
    }

    pub(crate) fn next_frame_with_ratio(
        &mut self,
        playback_ratio: f64,
    ) -> Result<(f32, f32), ProcessError> {
        let Some(source) = self.source.as_deref() else {
            self.finished = true;
            return Ok((0.0, 0.0));
        };
        if self.finished || self.start_frame >= self.end_frame {
            self.finished = true;
            return Ok((0.0, 0.0));
        }
        if playback_ratio <= 0.0 {
            self.finished = true;
            return Ok((0.0, 0.0));
        }
        let mipmaps = self.mipmaps.as_ref().ok_or_else(invalid_state)?;

        let current = read_frame(
            source,
            mipmaps,
            self.position,
            self.start_frame,
            self.end_frame,
            playback_ratio,
        );
        let current = self.crossfaded_frame(source, mipmaps, current, playback_ratio);
        let next_position = match self.direction {
            CompiledSampleDirection::Forward => self.position + playback_ratio,
            CompiledSampleDirection::Reverse => self.position - playback_ratio,
        };
        let gain = self.end_fade_gain(next_position);
        self.advance_position(next_position);
        Ok((current.0 * gain, current.1 * gain))
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn crossfaded_frame(
        &self,
        source: &PreparedAudio,
        mipmaps: &PreparedAudioMipmaps,
        current: (f32, f32),
        playback_ratio: f64,
    ) -> (f32, f32) {
        let Some(loop_region) = self.loop_region else {
            return current;
        };
        if loop_region.crossfade_frames == 0 {
            return current;
        }
        let crossfade_frames = loop_region.crossfade_frames as f64;
        let (other_position, current_gain, other_gain) = match self.direction {
            CompiledSampleDirection::Forward => {
                let crossfade_start = loop_region.end_frame as f64 - crossfade_frames;
                if self.position < crossfade_start || self.position >= loop_region.end_frame as f64
                {
                    return current;
                }
                let progress =
                    ((self.position - crossfade_start) / crossfade_frames).clamp(0.0, 1.0);
                let other_position =
                    loop_region.start_frame as f64 + (self.position - crossfade_start);
                (
                    other_position,
                    (progress * std::f64::consts::FRAC_PI_2).cos() as f32,
                    (progress * std::f64::consts::FRAC_PI_2).sin() as f32,
                )
            }
            CompiledSampleDirection::Reverse => {
                let crossfade_start = loop_region.start_frame as f64 + crossfade_frames;
                if self.position < loop_region.start_frame as f64
                    || self.position >= crossfade_start
                {
                    return current;
                }
                let progress =
                    ((crossfade_start - self.position) / crossfade_frames).clamp(0.0, 1.0);
                let other_position = loop_region.end_frame as f64
                    - 1.0
                    - (self.position - loop_region.start_frame as f64);
                (
                    other_position,
                    (progress * std::f64::consts::FRAC_PI_2).cos() as f32,
                    (progress * std::f64::consts::FRAC_PI_2).sin() as f32,
                )
            }
        };
        let other = read_frame(
            source,
            mipmaps,
            other_position,
            self.start_frame,
            self.end_frame,
            playback_ratio,
        );
        (
            current.0 * current_gain + other.0 * other_gain,
            current.1 * current_gain + other.1 * other_gain,
        )
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn end_fade_gain(&self, next_position: f64) -> f32 {
        if self.loop_region.is_some() {
            return 1.0;
        }
        let fade_length = (self.end_fade_frames as f64)
            .min(self.end_frame.saturating_sub(self.start_frame) as f64);
        if fade_length == 0.0 {
            return 1.0;
        }
        match self.direction {
            CompiledSampleDirection::Forward => {
                let fade_start = self.end_frame as f64 - fade_length;
                if next_position <= fade_start {
                    1.0
                } else {
                    ((self.end_frame as f64 - next_position) / fade_length).clamp(0.0, 1.0) as f32
                }
            }
            CompiledSampleDirection::Reverse => {
                let fade_start = self.start_frame as f64 + fade_length;
                if next_position >= fade_start {
                    1.0
                } else {
                    ((next_position - self.start_frame as f64) / fade_length).clamp(0.0, 1.0) as f32
                }
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn advance_position(&mut self, next_position: f64) {
        if let Some(loop_region) = self.loop_region {
            let loop_length = (loop_region.end_frame - loop_region.start_frame) as f64;
            self.position = match self.direction {
                CompiledSampleDirection::Forward
                    if next_position >= loop_region.end_frame as f64 =>
                {
                    loop_region.start_frame as f64
                        + (next_position - loop_region.end_frame as f64).rem_euclid(loop_length)
                }
                CompiledSampleDirection::Reverse
                    if next_position < loop_region.start_frame as f64 =>
                {
                    loop_region.start_frame as f64
                        + (next_position - loop_region.start_frame as f64).rem_euclid(loop_length)
                }
                _ => next_position,
            };
            return;
        }
        self.position = next_position;
        self.finished = match self.direction {
            CompiledSampleDirection::Forward => self.position >= self.end_frame as f64,
            CompiledSampleDirection::Reverse => self.position < self.start_frame as f64,
        };
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    pub(crate) fn root_note(&self) -> u8 {
        self.root_note
    }

    pub(crate) fn pitch_tracking(&self) -> bool {
        self.pitch_tracking
    }

    pub(crate) fn pitch_note_number(&self, note_number: u8) -> u8 {
        if self.pitch_tracking {
            note_number
        } else {
            self.root_note
        }
    }

    pub(crate) fn gain_linear(&self) -> f32 {
        self.gain_linear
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

fn stretch_interval_frames(stretch: Option<&mut StretchBackend>) -> Result<usize, ProcessError> {
    let Some(stretch) = stretch else {
        return Ok(1);
    };
    let mut frames = 1;
    for backend in stretch.backends.iter().flatten() {
        frames = frames.max(
            backend
                .interval_samples()
                .map_err(ProcessError::from_stretch_error)?,
        );
    }
    Ok(frames.max(1))
}

pub(crate) fn playback_ratio(note_number: u8, root_note: u8, tuning_ratio: f32) -> f64 {
    let semitones = f64::from(note_number) - f64::from(root_note);
    2.0_f64.powf(semitones / 12.0) * f64::from(tuning_ratio)
}

#[allow(clippy::cast_precision_loss)]
fn interpolate_tuning(start: f32, end: f32, frame: usize, frames: usize) -> f32 {
    if frames == 0 {
        return start;
    }
    let position = (frame as f32 / frames as f32).clamp(0.0, 1.0);
    start + (end - start) * position
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn max_output_for_input(input_frames: usize, duration_ratio: f64, input_fraction: f64) -> usize {
    if input_frames == 0 {
        return 0;
    }
    let limit = (input_frames as f64 + 1.0 - input_fraction) * duration_ratio;
    let mut output_frames = limit.ceil() as usize;
    output_frames = output_frames.saturating_sub(1);
    while output_frames > 0
        && ((output_frames as f64 / duration_ratio + input_fraction).floor() as usize)
            > input_frames
    {
        output_frames -= 1;
    }
    while (output_frames.saturating_add(1) as f64 / duration_ratio + input_fraction).floor()
        as usize
        <= input_frames
    {
        output_frames = output_frames.saturating_add(1);
    }
    output_frames
}

fn read_frame(
    source: &PreparedAudio,
    mipmaps: &PreparedAudioMipmaps,
    position: f64,
    start_frame: usize,
    end_frame: usize,
    playback_ratio: f64,
) -> (f32, f32) {
    let position = clamp_position(position, start_frame, end_frame);
    let left = mipmaps.sample_bandlimited(source, AudioChannel::Left, position, playback_ratio);
    let right = if source.channel_count() == 2 {
        mipmaps.sample_bandlimited(source, AudioChannel::Right, position, playback_ratio)
    } else {
        left
    };
    (left, right)
}

/// Keep a fractional read inside the playable region before band-limited interpolation.
#[allow(clippy::cast_precision_loss)]
fn clamp_position(position: f64, start_frame: usize, end_frame: usize) -> f64 {
    let last = end_frame.saturating_sub(1).max(start_frame);
    position.clamp(start_frame as f64, last as f64)
}

fn pitch_semitones(note_number: u8, tuning_cents: f32, root_note: u8, pitch_tracking: bool) -> f32 {
    let pitch_offset = if pitch_tracking {
        f32::from(note_number) - f32::from(root_note)
    } else {
        0.0
    };
    pitch_offset + tuning_cents / 100.0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sonalloy_dsp_sys::DspStretch;

    use super::{SampleRuntime, clamp_position, playback_ratio};
    use crate::asset::{
        PreparedAudio, PreparedAudioChannels, PreparedAudioMipmaps, SampleMetadata,
    };
    use crate::compiler::{
        CompiledSample, CompiledSampleDirection, CompiledSampleLoop, CompiledSamplePlayback,
        CompiledSampleTime, CompiledSampleZone, CompiledStretchLatency,
        CompiledStretchPresetLatency,
    };
    use crate::definition::SampleStretchOptions;
    use sonalloy_dsp_sys::StretchPreset;

    fn next_sample(runtime: &mut SampleRuntime, playback_ratio: f64) -> f32 {
        let (left, right) = runtime
            .next_frame_with_ratio(playback_ratio)
            .expect("sample read");
        f32::midpoint(left, right)
    }

    fn sample(values: &[f32]) -> PreparedAudio {
        PreparedAudio::new(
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
        )
    }

    fn stereo_sample(left: &[f32], right: &[f32]) -> PreparedAudio {
        assert_eq!(left.len(), right.len());
        PreparedAudio::new(
            48_000.0,
            SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: 2,
                bits_per_sample: Some(16),
                source_frames: left.len(),
            },
            PreparedAudioChannels::Stereo {
                left: Arc::from(left.to_vec()),
                right: Arc::from(right.to_vec()),
            },
        )
    }

    fn stretched_sample(time: CompiledSampleTime) -> CompiledSample {
        let values = vec![1.0; 1_024];
        stretched_sample_from_values(&values, time)
    }

    fn stretched_sample_from_values(values: &[f32], time: CompiledSampleTime) -> CompiledSample {
        let source = sample(values);
        let mut backend = DspStretch::new().expect("stretch allocation");
        backend
            .prepare(2, 48_000.0, StretchPreset::Default, 128, 64)
            .expect("stretch preparation");
        let input_latency = backend.input_latency().expect("input latency");
        let output_latency = backend.output_latency().expect("output latency");
        let playback = CompiledSamplePlayback {
            direction: CompiledSampleDirection::Forward,
            start_frame: 0,
            end_frame: source.frames,
            loop_region: None,
            time,
        };
        let zone = zone(source, playback);
        CompiledSample {
            note_off_behavior: crate::definition::SampleNoteOffBehavior::Release,
            normalize: None,
            zones: vec![zone].into_boxed_slice(),
            groups: Vec::new().into_boxed_slice(),
            stretch_latency: Some(CompiledStretchLatency {
                presets: [
                    Some(CompiledStretchPresetLatency {
                        input_frames: input_latency,
                        output_frames: output_latency,
                    }),
                    None,
                    None,
                ],
            }),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn render_stretch_blocks(
        compiled: &CompiledSample,
        block_size: usize,
        render_frames: usize,
        tuning_end: f32,
        tempo_bpm: f64,
    ) -> Vec<f32> {
        let spec =
            crate::process::ProcessSpec::new(48_000.0, 1_024, 0, 2).expect("valid process spec");
        let mut runtime = SampleRuntime::prepared(compiled, spec).expect("stretch runtime");
        runtime
            .start(compiled.zones.first())
            .expect("sample starts");
        let mut rendered = Vec::with_capacity(render_frames);
        let mut offset = 0;
        while offset < render_frames && !runtime.is_finished() {
            let frames = block_size.min(render_frames - offset);
            let mut mono = vec![0.0; frames];
            let mut left = vec![0.0; frames];
            let mut right = vec![0.0; frames];
            let tuning_start = tuning_end * offset as f32 / render_frames as f32;
            let tuning_block_end = tuning_end * (offset + frames) as f32 / render_frames as f32;
            runtime
                .render_stretched(
                    frames,
                    60,
                    tuning_start,
                    tuning_block_end,
                    tempo_bpm,
                    &mut mono,
                    &mut left,
                    &mut right,
                )
                .expect("stretch renders");
            rendered.extend(left);
            offset += frames;
        }
        rendered
    }

    fn zone(source: PreparedAudio, playback: CompiledSamplePlayback) -> CompiledSampleZone {
        let mipmaps = Arc::new(PreparedAudioMipmaps::new(&source));
        CompiledSampleZone {
            id: "test".to_owned(),
            source: Some(Arc::new(source)),
            mipmaps: Some(mipmaps),
            root_note: 60,
            pitch_tracking: true,
            gain_db: 0.0,
            normalize_gain_db: 0.0,
            effective_gain_db: 0.0,
            gain_linear: 1.0,
            key_min: 0,
            key_max: 127,
            velocity_min: 1,
            velocity_max: 127,
            group: None,
            playback,
            asset_path: "test.wav".to_owned(),
        }
    }

    fn one_shot(start_frame: usize, end_frame: usize) -> CompiledSamplePlayback {
        CompiledSamplePlayback {
            direction: CompiledSampleDirection::Forward,
            start_frame,
            end_frame,
            loop_region: None,
            time: CompiledSampleTime::Resample,
        }
    }

    #[test]
    fn root_note_and_octave_ratios_are_exact() {
        assert!((playback_ratio(60, 60, 1.0) - 1.0).abs() < 1.0e-12);
        assert!((playback_ratio(72, 60, 1.0) - 2.0).abs() < 1.0e-12);
        assert!((playback_ratio(48, 60, 1.0) - 0.5).abs() < 1.0e-12);
    }

    #[test]
    fn region_positions_stay_inside_the_playable_range() {
        assert!((clamp_position(3.25, 1, 5) - 3.25).abs() < 1.0e-12);
        assert!((clamp_position(10.0, 1, 5) - 4.0).abs() < 1.0e-12);
        assert!((clamp_position(-3.0, 1, 5) - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn sample_runtime_plays_only_the_compiled_region_and_finishes() {
        let tiny = zone(sample(&[0.1, 0.2, 0.3]), one_shot(0, 3));
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&tiny)).expect("sample start");
        let values: Vec<f32> = (0..5).map(|_| next_sample(&mut runtime, 1.0)).collect();
        assert!(values[..3].iter().all(|value| value.is_finite()));
        assert!(values[3..].iter().all(|value| value.abs() < 1.0e-6));
        assert!(runtime.is_finished());

        let zone = zone(
            sample(&[100.0, 101.0, 1.0, 2.0, 3.0, 4.0, 100.0, 101.0]),
            one_shot(2, 6),
        );
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&zone)).expect("sample start");
        let values: Vec<f32> = (0..6).map(|_| next_sample(&mut runtime, 1.0)).collect();
        assert!(values[..4].iter().all(|value| value.is_finite()));
        assert!(values[4..].iter().all(|value| value.abs() < 1.0e-6));
        assert!(runtime.is_finished());
        assert!(values[0] < 2.0);
        assert!(values[0] > 0.0);
    }

    #[test]
    fn forward_loop_wraps_fractional_and_large_overshoot() {
        let zone = zone(
            sample(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            CompiledSamplePlayback {
                direction: CompiledSampleDirection::Forward,
                start_frame: 0,
                end_frame: 7,
                loop_region: Some(CompiledSampleLoop {
                    start_frame: 2,
                    end_frame: 5,
                    crossfade_frames: 0,
                }),
                time: CompiledSampleTime::Resample,
            },
        );
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&zone)).expect("sample start");
        let first = next_sample(&mut runtime, 2.5);
        let second = next_sample(&mut runtime, 2.5);
        let third = next_sample(&mut runtime, 20.0);
        assert!(first.is_finite());
        assert!(second.is_finite());
        assert!(third.is_finite());
        assert!((runtime.position - 4.0).abs() < 1.0e-6);
        assert!(second > 2.0);
        assert!(second < 3.0);
        assert!((third - 2.0).abs() < 1.0e-6);
        assert!(!runtime.is_finished());
    }

    #[test]
    fn reverse_playback_starts_at_the_region_end_and_finishes_at_the_start() {
        let mut playback = one_shot(1, 9);
        playback.direction = CompiledSampleDirection::Reverse;
        let zone = zone(
            sample(&[100.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 100.0]),
            playback,
        );
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&zone)).expect("sample start");
        let values: Vec<f32> = (0..10).map(|_| next_sample(&mut runtime, 1.0)).collect();
        assert!(values[0] > values[1]);
        assert!(values[1] > values[2]);
        assert!(values[2] > values[3]);
        assert!(values[5] > 0.0);
        assert!(values[8..].iter().all(|value| value.abs() < 1.0e-6));
        assert!(runtime.is_finished());
    }

    #[test]
    fn reverse_loop_wraps_overshoot_and_boundary_positions() {
        for (name, ratio, expected_position) in [
            ("large overshoot", 20.0_f64, 3.0_f64),
            ("fractional loop boundary", 0.5_f64, 4.5_f64),
        ] {
            let zone = zone(
                sample(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
                CompiledSamplePlayback {
                    direction: CompiledSampleDirection::Reverse,
                    start_frame: 0,
                    end_frame: 7,
                    loop_region: Some(CompiledSampleLoop {
                        start_frame: 2,
                        end_frame: 5,
                        crossfade_frames: 0,
                    }),
                    time: CompiledSampleTime::Resample,
                },
            );
            let mut runtime = SampleRuntime::new();
            runtime.start(Some(&zone)).expect("sample start");
            let _ = next_sample(&mut runtime, 4.0);
            let value = next_sample(&mut runtime, ratio);

            assert!(value.is_finite(), "{name} produced a non-finite sample");
            assert_eq!(runtime.position.to_bits(), expected_position.to_bits());
            assert!(!runtime.is_finished());
        }
    }

    #[test]
    fn stereo_cubic_interpolation_uses_one_cursor_for_both_channels() {
        let left: Vec<f32> = (0..512)
            .map(|index| match index {
                1 => 1.0,
                3 => -1.0,
                _ => 0.0,
            })
            .collect();
        let right: Vec<f32> = left.iter().map(|value| value + 10.0).collect();
        let zone = zone(stereo_sample(&left, &right), one_shot(0, 512));
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&zone)).expect("sample start");
        let (left, right) = runtime.next_frame_with_ratio(1.5).expect("sample read");
        assert!(left.is_finite() && right.is_finite());
        assert!((right - left - 10.0).abs() < 1.0e-5);
    }

    #[test]
    fn crossfade_loop_is_finite_and_stays_within_constant_power_bound() {
        let zone = zone(
            sample(&[0.0, 0.0, 1.0, 1.0, 0.0, 0.0]),
            CompiledSamplePlayback {
                direction: CompiledSampleDirection::Forward,
                start_frame: 0,
                end_frame: 6,
                loop_region: Some(CompiledSampleLoop {
                    start_frame: 2,
                    end_frame: 6,
                    crossfade_frames: 2,
                }),
                time: CompiledSampleTime::Resample,
            },
        );
        let mut runtime = SampleRuntime::new();
        runtime.start(Some(&zone)).expect("sample start");
        let values: Vec<f32> = (0..32).map(|_| next_sample(&mut runtime, 1.0)).collect();
        assert!(values.iter().all(|value| value.is_finite()));
        assert!(values.iter().all(|value| value.abs() <= 1.5));
    }

    #[test]
    fn sample_runtime_fades_nonzero_ends_at_multiple_playback_ratios() {
        for (last_value, playback_ratio) in [(0.3, 1.0), (-0.8, 0.5), (0.8, 2.0)] {
            let mut values = vec![0.25; 2_048];
            *values.last_mut().expect("fixture has samples") = last_value;
            let zone = zone(sample(&values), one_shot(0, values.len()));
            let mut runtime = SampleRuntime::new();
            runtime.start(Some(&zone)).expect("sample start");
            let mut rendered = Vec::new();
            while !runtime.is_finished() {
                rendered.push(next_sample(&mut runtime, playback_ratio));
            }
            assert!(rendered.iter().all(|value| value.is_finite()));
            assert!(rendered.last().is_some_and(|value| value.abs() < 1.0e-6));
            assert!(
                rendered[rendered.len().saturating_sub(240)..]
                    .windows(2)
                    .all(|window| (window[1] - window[0]).abs() < 0.01)
            );
        }
    }

    #[test]
    fn sample_runtime_fade_is_bounds_safe_for_short_sources() {
        for values in [&[][..], &[1.0][..], &[1.0, 2.0][..], &[1.0, 2.0, 3.0][..]] {
            let zone = zone(sample(values), one_shot(0, values.len()));
            let mut runtime = SampleRuntime::new();
            runtime.start(Some(&zone)).expect("sample start");
            for _ in 0..8 {
                assert!(next_sample(&mut runtime, 0.5).is_finite());
            }
        }
    }

    #[test]
    fn fixed_stretch_keeps_a_constant_signal_finite_and_separates_duration() {
        let compiled = stretched_sample(CompiledSampleTime::FixedStretch {
            duration_ratio: 2.0,
            options: SampleStretchOptions::default(),
        });
        let mut runtime = SampleRuntime::prepared(
            &compiled,
            crate::process::ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec"),
        )
        .expect("stretch runtime prepares");
        runtime
            .start(compiled.zones.first())
            .expect("sample starts");
        let mut rendered = Vec::new();
        for _ in 0..200 {
            let mut mono = [0.0; 64];
            let mut left = [0.0; 64];
            let mut right = [0.0; 64];
            let finished = runtime
                .render_stretched(64, 60, 0.0, 0.0, 120.0, &mut mono, &mut left, &mut right)
                .expect("stretch renders");
            rendered.extend(left);
            if finished {
                break;
            }
        }
        assert!(rendered.iter().all(|sample| sample.is_finite()));
        assert!(
            rendered.iter().any(|sample| sample.abs() > 0.01),
            "max sample: {}",
            rendered
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0, f32::max)
        );
        assert!(rendered.len() >= 2_048);
        assert!(runtime.is_finished());
    }

    #[test]
    fn tempo_sync_uses_process_tempo_for_duration() {
        let compiled = stretched_sample(CompiledSampleTime::TempoSync {
            source_bpm: 120.0,
            options: SampleStretchOptions::default(),
        });
        let render_length = |tempo_bpm| {
            let mut runtime = SampleRuntime::prepared(
                &compiled,
                crate::process::ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec"),
            )
            .expect("stretch runtime prepares");
            runtime
                .start(compiled.zones.first())
                .expect("sample starts");
            let mut rendered = Vec::new();
            for _ in 0..200 {
                let mut mono = [0.0; 64];
                let mut left = [0.0; 64];
                let mut right = [0.0; 64];
                let finished = runtime
                    .render_stretched(
                        64, 60, 0.0, 0.0, tempo_bpm, &mut mono, &mut left, &mut right,
                    )
                    .expect("stretch renders");
                rendered.extend(left);
                if finished {
                    break;
                }
            }
            assert!(rendered.iter().all(|sample| sample.is_finite()));
            assert!(runtime.is_finished());
            rendered.len()
        };

        let at_120 = render_length(120.0);
        let at_60 = render_length(60.0);
        assert!(at_60 > at_120);
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn fixed_stretch_seek_and_flush_align_the_complete_one_shot() {
        let source_frames = 8_192;
        for duration_ratio in [0.5, 1.0, 2.0] {
            let compiled = stretched_sample_from_values(
                {
                    let mut values = vec![0.0; source_frames];
                    values[0] = 1.0;
                    *values.last_mut().expect("source has a last frame") = 1.0;
                    values
                }
                .as_slice(),
                CompiledSampleTime::FixedStretch {
                    duration_ratio,
                    options: SampleStretchOptions::default(),
                },
            );
            let rendered = render_stretch_blocks(&compiled, 1, 32_000, 0.0, 120.0);
            assert!(rendered.iter().all(|sample| sample.is_finite()));
            assert!(
                rendered[0].abs() > 0.01,
                "duration ratio {duration_ratio}: onset at {}",
                rendered[0]
            );
            let expected_end = (source_frames - 1) as f64 * duration_ratio;
            let last = rendered
                .iter()
                .rposition(|sample| sample.abs() > 0.01)
                .expect("rendered tail contains the closing impulse");
            let tail_error = (last as f64 - expected_end).abs();
            assert!(
                tail_error <= 64.0,
                "duration ratio {duration_ratio}: tail at {last}, expected {expected_end}"
            );
            let minimum_length = (source_frames as f64 * duration_ratio).ceil() as usize;
            assert!(
                rendered.len() >= minimum_length,
                "duration ratio {duration_ratio}: rendered {} frames",
                rendered.len()
            );
        }
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn stretch_tuning_automation_is_independent_of_host_block_size() {
        let source: Vec<f32> = (0..96_000)
            .map(|frame| {
                let phase = frame as f32 * 2.0 * std::f32::consts::PI * 220.0 / 48_000.0;
                phase.sin()
            })
            .collect();
        let compiled = stretched_sample_from_values(
            &source,
            CompiledSampleTime::FixedStretch {
                duration_ratio: 1.0,
                options: SampleStretchOptions::default(),
            },
        );
        let reference = render_stretch_blocks(&compiled, 32, 24_000, 1_200.0, 120.0);
        for block_size in [257, 1_024] {
            let candidate = render_stretch_blocks(&compiled, block_size, 24_000, 1_200.0, 120.0);
            assert_eq!(reference.len(), candidate.len());
            for (index, (expected, actual)) in reference.iter().zip(&candidate).enumerate() {
                assert!(
                    (expected - actual).abs() < 1.0e-5,
                    "block size {block_size}, frame {index}, expected {expected}, actual {actual}"
                );
            }
        }
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn tempo_sync_seek_and_flush_keep_onset_and_tail_aligned() {
        let source_frames = 8_192;
        let mut values = vec![0.0; source_frames];
        values[0] = 1.0;
        *values.last_mut().expect("source has a last frame") = 1.0;
        let compiled = stretched_sample_from_values(
            &values,
            CompiledSampleTime::TempoSync {
                source_bpm: 120.0,
                options: SampleStretchOptions::default(),
            },
        );
        for (tempo_bpm, duration_ratio) in [(120.0, 1.0), (60.0, 2.0)] {
            let rendered = render_stretch_blocks(&compiled, 257, 32_000, 0.0, tempo_bpm);
            assert!(rendered.iter().all(|sample| sample.is_finite()));
            assert!(
                rendered[0].abs() > 0.01,
                "tempo {tempo_bpm}: onset at {}",
                rendered[0]
            );
            let expected_end = (source_frames - 1) as f64 * duration_ratio;
            let last = rendered
                .iter()
                .rposition(|sample| sample.abs() > 0.01)
                .expect("rendered tail contains the closing impulse");
            let tail_error = (last as f64 - expected_end).abs();
            assert!(
                tail_error <= 64.0,
                "tempo {tempo_bpm}: tail at {last}, expected {expected_end}"
            );
            let minimum_length = (source_frames as f64 * duration_ratio).ceil() as usize;
            assert!(
                rendered.len() >= minimum_length,
                "tempo {tempo_bpm}: rendered {} frames",
                rendered.len()
            );
        }
    }
}
