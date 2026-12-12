use std::sync::Arc;

use realfft::num_complex::Complex;

use crate::compiler::spectral::PreparedSpectralAsset;
use crate::compiler::{CompiledSpectral, cents_to_ratio, midi_note_frequency};
use crate::definition::PhaseMode;
use crate::parameter::generator::{
    SPECTRAL_BLUR, SPECTRAL_FREEZE, SPECTRAL_MORPH, SPECTRAL_POSITION, SPECTRAL_SHIFT,
};
use crate::process::{NoteId, ProcessError, ProcessSpec};

use super::super::dsp::one_pole;
use super::super::modulation::{LayerGeneratorTargetSpan, ValueSpan};
use super::{deterministic_phase, ensure_finite, validate_generator_span};

const TAU: f32 = std::f32::consts::TAU;
const PI: f32 = std::f32::consts::PI;
const BLUR_SILENCE_THRESHOLD: f32 = 1.0e-5;
const PEAK_FLOOR_RATIO: f32 = 1.0e-4;

#[derive(Clone, Copy)]
struct SpectralFramePosition {
    lower: usize,
    upper: usize,
    mix: f32,
}

#[derive(Clone, Copy)]
struct SpectralBinValues {
    magnitude: f32,
    frequency: f32,
    phase: f32,
}

#[allow(clippy::struct_excessive_bools)]
pub(crate) struct SpectralRuntime {
    source: Option<Arc<PreparedSpectralAsset>>,
    source_b: Option<Arc<PreparedSpectralAsset>>,
    asset_b_required: bool,
    synthesis_plan: Arc<crate::compiler::spectral::SpectralSynthesisPlan>,
    root_note: u8,
    phase_mode: PhaseMode,
    channels: usize,
    phase_left: Vec<f32>,
    phase_right: Vec<f32>,
    phase_reference: Vec<f32>,
    phase_initialized: bool,
    mid_magnitudes: Vec<f32>,
    left_magnitudes: Vec<f32>,
    right_magnitudes: Vec<f32>,
    peak_indices: Vec<usize>,
    analysis_left: Vec<SpectralBinValues>,
    analysis_right: Vec<SpectralBinValues>,
    blur_initialized: bool,
    inverse_input: Vec<Complex<f32>>,
    inverse_output: Vec<f32>,
    inverse_scratch: Vec<Complex<f32>>,
    ola_left: Vec<f32>,
    ola_right: Vec<f32>,
    scan_progress: f64,
    read_position: usize,
    samples_until_next_frame: usize,
    output_position: usize,
    last_scheduled_end: usize,
    last_frame_index: usize,
    last_transient_frame: Option<usize>,
    source_exhausted: bool,
}

impl SpectralRuntime {
    pub(super) fn new(
        compiled: &CompiledSpectral,
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let fft_size = compiled.synthesis_plan.fft_size();
        let hop_size = compiled.synthesis_plan.hop_size();
        if fft_size != compiled.fft_size
            || hop_size != compiled.hop_size
            || compiled.synthesis_plan.bin_count() != fft_size / 2 + 1
        {
            return Err(ProcessError::invalid_state());
        }
        let channels = if let Some(source) = &compiled.source {
            if !source.check_layout()
                || source.sample_rate.total_cmp(&spec.sample_rate) != std::cmp::Ordering::Equal
                || source.fft_size != fft_size
                || source.hop_size != hop_size
            {
                return Err(ProcessError::invalid_state());
            }
            if let Some(source_b) = &compiled.source_b {
                if !source_b.check_layout()
                    || source_b.sample_rate.total_cmp(&spec.sample_rate)
                        != std::cmp::Ordering::Equal
                    || source_b.fft_size != fft_size
                    || source_b.hop_size != hop_size
                    || source_b.channels != source.channels
                {
                    return Err(ProcessError::invalid_state());
                }
            }
            source.channels
        } else {
            1
        };
        let bin_count = fft_size / 2 + 1;
        let ola_capacity = fft_size.saturating_add(hop_size).max(fft_size);
        Ok(Self {
            source: compiled.source.clone(),
            source_b: compiled.source_b.clone(),
            asset_b_required: compiled.asset_b_path.is_some(),
            synthesis_plan: Arc::clone(&compiled.synthesis_plan),
            root_note: compiled.root_note,
            phase_mode: compiled.phase_mode,
            channels,
            phase_left: vec![0.0; bin_count],
            phase_right: vec![0.0; bin_count],
            phase_reference: vec![0.0; bin_count],
            phase_initialized: false,
            mid_magnitudes: vec![0.0; bin_count],
            left_magnitudes: vec![0.0; bin_count],
            right_magnitudes: vec![0.0; bin_count],
            peak_indices: vec![0; bin_count / 2 + 1],
            analysis_left: vec![
                SpectralBinValues {
                    magnitude: 0.0,
                    frequency: 0.0,
                    phase: 0.0,
                };
                bin_count
            ],
            analysis_right: vec![
                SpectralBinValues {
                    magnitude: 0.0,
                    frequency: 0.0,
                    phase: 0.0,
                };
                bin_count
            ],
            blur_initialized: false,
            inverse_input: vec![Complex::new(0.0, 0.0); bin_count],
            inverse_output: vec![0.0; fft_size],
            inverse_scratch: vec![
                Complex::new(0.0, 0.0);
                compiled.synthesis_plan.inverse_scratch_len()
            ],
            ola_left: vec![0.0; ola_capacity],
            ola_right: vec![0.0; ola_capacity],
            scan_progress: 0.0,
            read_position: 0,
            samples_until_next_frame: 0,
            output_position: 0,
            last_scheduled_end: 0,
            last_frame_index: 0,
            last_transient_frame: None,
            source_exhausted: false,
        })
    }

    pub(super) fn carry_over_free_run_phases(&mut self, previous: &Self) {
        if self.phase_mode != PhaseMode::FreeRun {
            return;
        }
        self.phase_left.copy_from_slice(&previous.phase_left);
        self.phase_right.copy_from_slice(&previous.phase_right);
        self.phase_reference
            .copy_from_slice(&previous.phase_reference);
        self.phase_initialized = previous.phase_initialized;
    }

    pub(super) fn start(
        &mut self,
        note_id: NoteId,
        layer_index: usize,
    ) -> Result<(), ProcessError> {
        if self.source.is_none() || (self.asset_b_required && self.source_b.is_none()) {
            return Err(ProcessError::invalid_state());
        }
        self.reset_note_state();
        match self.phase_mode {
            PhaseMode::Reset => {
                self.phase_left.fill(0.0);
                self.phase_right.fill(0.0);
                self.phase_reference.fill(0.0);
                self.phase_initialized = false;
            }
            PhaseMode::FreeRun => {}
            PhaseMode::RandomDeterministic => {
                for index in 0..self.phase_left.len() {
                    let phase = (deterministic_phase(note_id, layer_index, index) - 0.5) * TAU;
                    self.phase_left[index] = phase;
                    self.phase_right[index] = phase;
                    self.phase_reference[index] = phase;
                }
                self.phase_initialized = true;
            }
        }
        Ok(())
    }

    pub(super) fn active_intrinsic_latency_frames(&self) -> usize {
        self.source
            .as_ref()
            .map_or(0, |source| source.latency_frames)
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
    ) -> Result<bool, ProcessError> {
        let LayerGeneratorTargetSpan::Spectral {
            position,
            freeze,
            blur,
            shift,
            morph,
        } = targets
        else {
            return Err(ProcessError::invalid_state());
        };
        validate_generator_span(position, SPECTRAL_POSITION)?;
        validate_generator_span(freeze, SPECTRAL_FREEZE)?;
        validate_generator_span(blur, SPECTRAL_BLUR)?;
        validate_generator_span(shift, SPECTRAL_SHIFT)?;
        if let Some(morph) = morph {
            validate_generator_span(morph, SPECTRAL_MORPH)?;
        }
        if mono.len() < frames || left.len() < frames || right.len() < frames {
            return Err(ProcessError::invalid_state());
        }
        mono[..frames].fill(0.0);
        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        let source = self
            .source
            .clone()
            .ok_or_else(ProcessError::invalid_state)?;
        let source_b = self.source_b.clone();
        if self.asset_b_required && source_b.is_none() {
            return Err(ProcessError::invalid_state());
        }
        if frames == 0 {
            return Ok(self.is_finished());
        }
        let tuning = ValueSpan::linear(tuning_start, tuning_end);
        let morph = morph.unwrap_or(ValueSpan::linear(0.0, 0.0));
        let hop_size = self.synthesis_plan.hop_size();
        for offset in 0..frames {
            if self.samples_until_next_frame == 0 {
                let position_value = position.value_at(offset, frames);
                let freeze_value = freeze.value_at(offset, frames);
                let blur_value = blur.value_at(offset, frames);
                let shift_value = shift.value_at(offset, frames);
                let tuning_value = tuning.value_at(offset, frames);
                let morph_value = morph.value_at(offset, frames);
                let pitch_ratio = pitch_ratio(note_number, tuning_value, self.root_note)?;
                let mut frame_scheduled = false;
                if !self.source_exhausted {
                    let normalized_position = f64::from(position_value) + self.scan_progress;
                    if let Some(source_position) =
                        Self::source_frame_position(&source, normalized_position)
                    {
                        let source_b_position = source_b.as_ref().and_then(|source_b| {
                            Self::source_frame_position(source_b, normalized_position)
                        });
                        self.add_spectral_frame(
                            &source,
                            source_b.as_deref(),
                            Some(source_position),
                            source_b_position,
                            pitch_ratio,
                            shift_value,
                            blur_value,
                            morph_value,
                            sample_rate,
                        )?;
                        frame_scheduled = true;
                        self.advance_scan(&source, freeze_value);
                    } else {
                        self.source_exhausted = true;
                    }
                }
                if self.source_exhausted && !frame_scheduled {
                    if self.blur_tail_active(blur_value) {
                        self.add_spectral_frame(
                            &source,
                            source_b.as_deref(),
                            None,
                            None,
                            pitch_ratio,
                            shift_value,
                            blur_value,
                            morph_value,
                            sample_rate,
                        )?;
                        frame_scheduled = true;
                    } else {
                        self.mid_magnitudes.fill(0.0);
                    }
                }
                if frame_scheduled {
                    self.last_scheduled_end = self.last_scheduled_end.max(
                        self.output_position
                            .saturating_add(self.synthesis_plan.fft_size()),
                    );
                }
                self.samples_until_next_frame = hop_size;
            }
            let left_sample = Self::take_ola_sample(self.read_position, &mut self.ola_left);
            let right_sample = if self.channels == 2 {
                Self::take_ola_sample(self.read_position, &mut self.ola_right)
            } else {
                left_sample
            };
            mono[offset] = f32::midpoint(left_sample, right_sample);
            left[offset] = left_sample;
            right[offset] = right_sample;
            self.samples_until_next_frame = self.samples_until_next_frame.saturating_sub(1);
            self.read_position = (self.read_position + 1) % self.ola_left.len();
            self.output_position = self.output_position.saturating_add(1);
        }
        ensure_finite(&mono[..frames])?;
        ensure_finite(&left[..frames])?;
        ensure_finite(&right[..frames])?;
        Ok(self.is_finished())
    }

    fn source_frame_position(
        source: &PreparedSpectralAsset,
        normalized_position: f64,
    ) -> Option<SpectralFramePosition> {
        #[allow(clippy::cast_precision_loss)]
        let source_frames = source.source_frames as f64;
        #[allow(clippy::cast_precision_loss)]
        let hop_size = source.hop_size as f64;
        let frame_position = normalized_position * source_frames / hop_size;
        #[allow(clippy::cast_precision_loss)]
        let last_frame = source.spectral_frame_count.saturating_sub(1) as f64;
        if !frame_position.is_finite() || frame_position > last_frame + f64::EPSILON {
            return None;
        }
        let clamped = frame_position.max(0.0).min(last_frame);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lower = clamped.floor() as usize;
        let upper = lower.saturating_add(1).min(source.spectral_frame_count - 1);
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let mix = (clamped - lower as f64) as f32;
        Some(SpectralFramePosition { lower, upper, mix })
    }

    fn advance_scan(&mut self, source: &PreparedSpectralAsset, freeze: f32) {
        #[allow(clippy::cast_precision_loss)]
        let hop_ratio = source.hop_size as f64 / source.source_frames as f64;
        self.scan_progress += hop_ratio * f64::from(1.0 - freeze);
    }

    fn is_transient_frame(
        &mut self,
        source: &PreparedSpectralAsset,
        position: Option<SpectralFramePosition>,
    ) -> bool {
        let Some(position) = position else {
            return false;
        };
        let current = position.lower;
        let mut transient = false;
        if self.last_frame_index < current {
            let end = current.min(source.transient_flags.len().saturating_sub(1));
            transient = source
                .transient_flags
                .get(self.last_frame_index + 1..=end)
                .is_some_and(|flags| flags.iter().any(|flag| *flag));
            self.last_frame_index = current;
        }
        // The analysis window of the frame after an onset still contains the transient.
        if self.last_transient_frame == Some(current.saturating_sub(1)) {
            transient = true;
        }
        if transient {
            self.last_transient_frame = Some(current);
        }
        transient
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    fn add_spectral_frame(
        &mut self,
        source_a: &PreparedSpectralAsset,
        source_b: Option<&PreparedSpectralAsset>,
        source_a_position: Option<SpectralFramePosition>,
        secondary_position: Option<SpectralFramePosition>,
        pitch_ratio: f32,
        shift_hz: f32,
        blur_seconds: f32,
        morph: f32,
        sample_rate: f64,
    ) -> Result<(), ProcessError> {
        let bin_count = self.synthesis_plan.bin_count();
        let fft_size = self.synthesis_plan.fft_size();
        let hop_size = self.synthesis_plan.hop_size();
        let nyquist = source_a.sample_rate * 0.5;
        let is_transient = self.is_transient_frame(source_a, source_a_position);
        let initialize_phase = !self.phase_initialized;
        let initialize_blur = !self.blur_initialized;
        let blur_alpha = Self::blur_alpha(blur_seconds, sample_rate, hop_size)?;

        for bin in 0..bin_count {
            let destination_frequency = bin as f64 * source_a.sample_rate / fft_size as f64;
            let source_bin_frequency =
                (destination_frequency - f64::from(shift_hz)) / f64::from(pitch_ratio);
            let source_bin = (source_bin_frequency * fft_size as f64 / source_a.sample_rate)
                .round()
                .clamp(0.0, (bin_count - 1) as f64) as usize;

            let left_values = Self::spectral_bin_values(
                source_a,
                source_b,
                source_a_position,
                secondary_position,
                0,
                source_bin,
                morph,
            )?;
            let right_values = if self.channels == 2 {
                Self::spectral_bin_values(
                    source_a,
                    source_b,
                    source_a_position,
                    secondary_position,
                    1,
                    source_bin,
                    morph,
                )?
            } else {
                left_values
            };
            self.analysis_left[bin] = left_values;
            self.analysis_right[bin] = right_values;
            let (left_magnitude, right_magnitude) = if initialize_blur || blur_seconds <= 0.0 {
                (left_values.magnitude, right_values.magnitude)
            } else {
                (
                    one_pole(self.left_magnitudes[bin], left_values.magnitude, blur_alpha),
                    one_pole(
                        self.right_magnitudes[bin],
                        right_values.magnitude,
                        blur_alpha,
                    ),
                )
            };
            self.left_magnitudes[bin] = left_magnitude;
            self.right_magnitudes[bin] = right_magnitude;
            let mid = f64::midpoint(
                f64::from(left_magnitude) * f64::from(left_magnitude),
                f64::from(right_magnitude) * f64::from(right_magnitude),
            )
            .sqrt() as f32;
            self.mid_magnitudes[bin] = mid;
        }

        if is_transient || initialize_phase {
            for bin in 0..bin_count {
                let left = self.analysis_left[bin];
                let right = self.analysis_right[bin];
                self.phase_left[bin] = wrap_phase(left.phase);
                self.phase_right[bin] = wrap_phase(right.phase);
                self.phase_reference[bin] = self.phase_left[bin];
            }
            self.phase_initialized = true;
            self.blur_initialized = true;
            return self.synthesize_frame(source_a, pitch_ratio, shift_hz, nyquist);
        }

        let maximum = self.mid_magnitudes.iter().copied().fold(0.0_f32, f32::max);
        let peak_floor = PEAK_FLOOR_RATIO * maximum;
        let mut peak_count = 0;
        for bin in 1..bin_count.saturating_sub(1) {
            let current = self.mid_magnitudes[bin];
            if current > self.mid_magnitudes[bin - 1]
                && current >= self.mid_magnitudes[bin + 1]
                && current > peak_floor
            {
                self.peak_indices[peak_count] = bin;
                peak_count += 1;
            }
        }
        if peak_count == 0 {
            self.blur_initialized = true;
            return self.synthesize_frame(source_a, pitch_ratio, shift_hz, nyquist);
        }

        for peak in 0..peak_count {
            let peak_bin = self.peak_indices[peak];
            let left_analysis = self.analysis_left[peak_bin];
            let right_analysis = self.analysis_right[peak_bin];
            let left_weight =
                f64::from(left_analysis.magnitude) * f64::from(left_analysis.magnitude);
            let right_weight =
                f64::from(right_analysis.magnitude) * f64::from(right_analysis.magnitude);
            let total_weight = left_weight + right_weight + 1.0e-12;
            let instantaneous = (left_weight * f64::from(left_analysis.frequency)
                + right_weight * f64::from(right_analysis.frequency))
                / total_weight;
            let advance = f64::from(TAU)
                * (instantaneous * f64::from(pitch_ratio) + f64::from(shift_hz))
                * hop_size as f64
                / sample_rate;
            let reference = wrap_phase(self.phase_reference[peak_bin] + advance as f32);
            self.phase_reference[peak_bin] = reference;
            let dominant_left = self.left_magnitudes[peak_bin] >= self.right_magnitudes[peak_bin];
            let peak_left = left_analysis.phase;
            let peak_right = right_analysis.phase;

            let low = if peak == 0 {
                0
            } else {
                usize::midpoint(self.peak_indices[peak - 1], peak_bin) + 1
            };
            let high = if peak + 1 == peak_count {
                bin_count - 1
            } else {
                usize::midpoint(peak_bin, self.peak_indices[peak + 1])
            };
            for bin in low..=high {
                let analysis_left = self.analysis_left[bin].phase;
                let analysis_right = self.analysis_right[bin].phase;
                let (dominant_offset, subordinate_offset) = if dominant_left {
                    (analysis_left - peak_left, analysis_right - analysis_left)
                } else {
                    (analysis_right - peak_right, analysis_left - analysis_right)
                };
                let dominant = wrap_phase(reference + dominant_offset);
                let subordinate = wrap_phase(dominant + subordinate_offset);
                if dominant_left {
                    self.phase_left[bin] = dominant;
                    self.phase_right[bin] = subordinate;
                } else {
                    self.phase_right[bin] = dominant;
                    self.phase_left[bin] = subordinate;
                }
                self.phase_reference[bin] = dominant;
            }
        }
        self.blur_initialized = true;
        self.synthesize_frame(source_a, pitch_ratio, shift_hz, nyquist)
    }

    #[allow(clippy::cast_precision_loss)]
    fn synthesize_frame(
        &mut self,
        source: &PreparedSpectralAsset,
        pitch_ratio: f32,
        shift_hz: f32,
        nyquist: f64,
    ) -> Result<(), ProcessError> {
        let plan = Arc::clone(&self.synthesis_plan);
        let bin_count = plan.bin_count();
        let normalization = 1.0 / plan.fft_size() as f32;
        let read_position = self.read_position;
        let capacity = self.ola_left.len();
        for channel in 0..self.channels {
            self.inverse_input.fill(Complex::new(0.0, 0.0));
            for bin in 0..bin_count {
                let nominal_frequency = bin as f64 * source.sample_rate / source.fft_size as f64;
                let destination_frequency =
                    nominal_frequency * f64::from(pitch_ratio) + f64::from(shift_hz);
                if bin > 0
                    && (!destination_frequency.is_finite()
                        || !(0.0..=nyquist).contains(&destination_frequency))
                {
                    continue;
                }
                let (magnitude, phase) = if channel == 0 {
                    (self.left_magnitudes[bin], self.phase_left[bin])
                } else {
                    (self.right_magnitudes[bin], self.phase_right[bin])
                };
                if magnitude == 0.0 {
                    continue;
                }
                self.inverse_input[bin] =
                    Complex::new(magnitude * phase.cos(), magnitude * phase.sin());
            }
            let last_bin = bin_count.saturating_sub(1);
            self.inverse_input[0].im = 0.0;
            self.inverse_input[last_bin].im = 0.0;
            plan.inverse(
                &mut self.inverse_input,
                &mut self.inverse_output,
                &mut self.inverse_scratch,
            )
            .map_err(|_| ProcessError::invalid_state())?;
            for (offset, sample) in self.inverse_output.iter().copied().enumerate() {
                let index = (read_position + offset) % capacity;
                let output = if channel == 0 {
                    &mut self.ola_left
                } else {
                    &mut self.ola_right
                };
                output[index] += sample * normalization * plan.synthesis_window()[offset];
            }
        }
        Ok(())
    }

    fn spectral_bin_values(
        source_a: &PreparedSpectralAsset,
        source_b: Option<&PreparedSpectralAsset>,
        source_a_position: Option<SpectralFramePosition>,
        secondary_position: Option<SpectralFramePosition>,
        channel: usize,
        bin: usize,
        morph: f32,
    ) -> Result<SpectralBinValues, ProcessError> {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let nominal_frequency = bin as f32 * source_a.sample_rate as f32 / source_a.fft_size as f32;
        let magnitude_a = Self::frame_value(
            source_a,
            &source_a.magnitudes,
            channel,
            bin,
            source_a_position,
        )?;
        let frequency_a = Self::frame_value(
            source_a,
            &source_a.instantaneous_frequencies_hz,
            channel,
            bin,
            source_a_position,
        )?;
        let phase_a = Self::frame_phase(source_a, channel, bin, source_a_position)?;
        let Some(source_b) = source_b else {
            return Ok(SpectralBinValues {
                magnitude: magnitude_a,
                frequency: if source_a_position.is_some() {
                    frequency_a
                } else {
                    nominal_frequency
                },
                phase: phase_a,
            });
        };
        let magnitude_b = Self::frame_value(
            source_b,
            &source_b.magnitudes,
            channel,
            bin,
            secondary_position,
        )?;
        let frequency_b = Self::frame_value(
            source_b,
            &source_b.instantaneous_frequencies_hz,
            channel,
            bin,
            secondary_position,
        )?;
        let phase_b = Self::frame_phase(source_b, channel, bin, secondary_position)?;
        if morph <= 0.0 {
            return Ok(SpectralBinValues {
                magnitude: magnitude_a,
                frequency: if source_a_position.is_some() {
                    frequency_a
                } else {
                    nominal_frequency
                },
                phase: phase_a,
            });
        }
        if morph >= 1.0 {
            return Ok(SpectralBinValues {
                magnitude: magnitude_b,
                frequency: if secondary_position.is_some() {
                    frequency_b
                } else {
                    nominal_frequency
                },
                phase: phase_b,
            });
        }
        let weight_a = f64::from(1.0 - morph) * f64::from(magnitude_a) * f64::from(magnitude_a);
        let weight_b = f64::from(morph) * f64::from(magnitude_b) * f64::from(magnitude_b);
        let total_weight = weight_a + weight_b;
        if !total_weight.is_finite() {
            return Err(ProcessError::non_finite());
        }
        let frequency = if total_weight > f64::EPSILON {
            #[allow(clippy::cast_possible_truncation)]
            {
                ((weight_a * f64::from(frequency_a) + weight_b * f64::from(frequency_b))
                    / total_weight) as f32
            }
        } else {
            nominal_frequency
        };
        #[allow(clippy::cast_possible_truncation)]
        let magnitude = total_weight.sqrt() as f32;
        Ok(SpectralBinValues {
            magnitude,
            frequency,
            phase: wrap_phase(phase_a + wrap_phase(phase_b - phase_a) * morph),
        })
    }

    fn frame_phase(
        source: &PreparedSpectralAsset,
        channel: usize,
        bin: usize,
        position: Option<SpectralFramePosition>,
    ) -> Result<f32, ProcessError> {
        let Some(position) = position else {
            return Ok(0.0);
        };
        let lower_index = source
            .index(channel, position.lower, bin)
            .ok_or_else(ProcessError::invalid_state)?;
        let upper_index = source
            .index(channel, position.upper, bin)
            .ok_or_else(ProcessError::invalid_state)?;
        let lower = source
            .phases
            .get(lower_index)
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        let upper = source
            .phases
            .get(upper_index)
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        Ok(wrap_phase(lower + wrap_phase(upper - lower) * position.mix))
    }

    fn frame_value(
        source: &PreparedSpectralAsset,
        values: &[f32],
        channel: usize,
        bin: usize,
        position: Option<SpectralFramePosition>,
    ) -> Result<f32, ProcessError> {
        let Some(position) = position else {
            return Ok(0.0);
        };
        let lower_index = source
            .index(channel, position.lower, bin)
            .ok_or_else(ProcessError::invalid_state)?;
        let upper_index = source
            .index(channel, position.upper, bin)
            .ok_or_else(ProcessError::invalid_state)?;
        let lower = values
            .get(lower_index)
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        let upper = values
            .get(upper_index)
            .copied()
            .ok_or_else(ProcessError::invalid_state)?;
        Ok(lower + (upper - lower) * position.mix)
    }

    fn blur_alpha(
        blur_seconds: f32,
        sample_rate: f64,
        hop_size: usize,
    ) -> Result<f32, ProcessError> {
        if blur_seconds <= 0.0 {
            return Ok(1.0);
        }
        #[allow(clippy::cast_precision_loss)]
        let exponent = -(hop_size as f64) / (f64::from(blur_seconds) * sample_rate);
        #[allow(clippy::cast_possible_truncation)]
        let alpha = (1.0 - exponent.exp()) as f32;
        if alpha.is_finite() {
            Ok(alpha)
        } else {
            Err(ProcessError::non_finite())
        }
    }

    fn blur_tail_active(&self, blur_seconds: f32) -> bool {
        blur_seconds > 0.0 && !self.blur_is_silent()
    }

    fn blur_is_silent(&self) -> bool {
        #[allow(clippy::cast_precision_loss)]
        let threshold = BLUR_SILENCE_THRESHOLD * self.synthesis_plan.fft_size() as f32;
        self.mid_magnitudes
            .iter()
            .all(|value| value.abs() <= threshold)
    }

    fn is_finished(&self) -> bool {
        self.source_exhausted
            && self.blur_is_silent()
            && self.output_position >= self.last_scheduled_end
    }

    fn take_ola_sample(read_position: usize, buffer: &mut [f32]) -> f32 {
        let sample = buffer[read_position];
        buffer[read_position] = 0.0;
        sample
    }

    pub(super) fn reset(&mut self) {
        self.reset_note_state();
        self.phase_left.fill(0.0);
        self.phase_right.fill(0.0);
        self.phase_reference.fill(0.0);
        self.phase_initialized = false;
    }

    fn reset_note_state(&mut self) {
        self.inverse_input.fill(Complex::new(0.0, 0.0));
        self.inverse_output.fill(0.0);
        self.inverse_scratch.fill(Complex::new(0.0, 0.0));
        self.ola_left.fill(0.0);
        self.ola_right.fill(0.0);
        self.mid_magnitudes.fill(0.0);
        self.blur_initialized = false;
        self.scan_progress = 0.0;
        self.read_position = 0;
        self.samples_until_next_frame = 0;
        self.output_position = 0;
        self.last_scheduled_end = 0;
        self.last_frame_index = 0;
        self.last_transient_frame = None;
        self.source_exhausted = false;
    }
}

fn pitch_ratio(note_number: u8, tuning_cents: f32, root_note: u8) -> Result<f32, ProcessError> {
    let note_frequency = midi_note_frequency(note_number, cents_to_ratio(tuning_cents));
    let root_frequency = midi_note_frequency(root_note, 1.0);
    let ratio = note_frequency / root_frequency;
    if ratio.is_finite() && ratio > 0.0 {
        Ok(ratio)
    } else {
        Err(ProcessError::InvalidFrequency)
    }
}

fn wrap_phase(value: f32) -> f32 {
    (value + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{LayerGeneratorTargetSpan, SpectralRuntime};
    use crate::asset::{PreparedAudio, PreparedAudioChannels, SampleMetadata};
    use crate::compiler::spectral::prepare_spectral_asset;
    use crate::compiler::{CompiledSpectral, CompiledSpectralParameters};
    use crate::definition::PhaseMode;
    use crate::parameter::ParameterHandle;
    use crate::process::ProcessSpec;
    use crate::runtime::modulation::ValueSpan;

    fn test_runtime(reset_phase: bool) -> SpectralRuntime {
        test_runtime_with(reset_phase, 1024, false, false)
    }

    fn test_runtime_with(
        reset_phase: bool,
        fft_size: usize,
        stereo: bool,
        morph: bool,
    ) -> SpectralRuntime {
        let frame_count = fft_size * 4;
        let left_samples = (0..frame_count)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let time = index as f32 / 48_000.0;
                (std::f32::consts::TAU * 440.0 * time).sin()
            })
            .collect::<Vec<_>>();
        let right_samples = (0..frame_count)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let time = index as f32 / 48_000.0;
                (std::f32::consts::TAU * 440.0 * time).cos()
            })
            .collect::<Vec<_>>();
        let make_audio = |left: Vec<f32>, right: Vec<f32>| {
            PreparedAudio::new(
                48_000.0,
                SampleMetadata {
                    source_sample_rate: 48_000,
                    source_channels: usize::from(stereo) + 1,
                    bits_per_sample: Some(32),
                    source_frames: frame_count,
                },
                if stereo {
                    PreparedAudioChannels::Stereo {
                        left: Arc::from(left.into_boxed_slice()),
                        right: Arc::from(right.into_boxed_slice()),
                    }
                } else {
                    PreparedAudioChannels::Mono {
                        samples: Arc::from(left.into_boxed_slice()),
                    }
                },
            )
        };
        let audio = make_audio(left_samples, right_samples);
        let source = Arc::new(prepare_spectral_asset(&audio, fft_size).expect("spectral source"));
        let source_b = morph.then(|| {
            let left = (0..frame_count)
                .map(|index| {
                    #[allow(clippy::cast_precision_loss)]
                    let time = index as f32 / 48_000.0;
                    (std::f32::consts::TAU * 880.0 * time).sin()
                })
                .collect::<Vec<_>>();
            let right = (0..frame_count)
                .map(|index| {
                    #[allow(clippy::cast_precision_loss)]
                    let time = index as f32 / 48_000.0;
                    (std::f32::consts::TAU * 550.0 * time).sin()
                })
                .collect::<Vec<_>>();
            Arc::new(
                prepare_spectral_asset(&make_audio(left, right), fft_size).expect("morph source"),
            )
        });
        let synthesis_plan = Arc::new(
            crate::compiler::spectral::SpectralSynthesisPlan::new(fft_size).expect("spectral plan"),
        );
        SpectralRuntime::new(
            &CompiledSpectral {
                source: Some(source),
                source_b,
                asset_a_path: "fixture.wav".to_owned(),
                asset_a_sha256_specified: false,
                asset_b_path: morph.then(|| "morph.wav".to_owned()),
                asset_b_sha256_specified: false,
                root_note: 60,
                fft_size,
                hop_size: fft_size / 4,
                phase_mode: if reset_phase {
                    PhaseMode::Reset
                } else {
                    PhaseMode::FreeRun
                },
                parameters: CompiledSpectralParameters {
                    position: ParameterHandle::new(0),
                    freeze: ParameterHandle::new(1),
                    blur: ParameterHandle::new(2),
                    shift: ParameterHandle::new(3),
                    morph: morph.then(|| ParameterHandle::new(4)),
                },
                synthesis_plan,
                latency_frames: fft_size - fft_size / 4,
            },
            ProcessSpec::new(48_000.0, 64, 0, 2).expect("process spec"),
        )
        .expect("spectral runtime")
    }

    fn targets(position: f32, freeze: f32, shift: f32) -> LayerGeneratorTargetSpan {
        targets_with_blur(position, freeze, 0.0, shift)
    }

    fn targets_with_blur(
        position: f32,
        freeze: f32,
        blur: f32,
        shift: f32,
    ) -> LayerGeneratorTargetSpan {
        let position = ValueSpan::linear(position, position);
        LayerGeneratorTargetSpan::Spectral {
            position,
            freeze: ValueSpan::linear(freeze, freeze),
            blur: ValueSpan::linear(blur, blur),
            shift: ValueSpan::linear(shift, shift),
            morph: None,
        }
    }

    fn render(
        runtime: &mut SpectralRuntime,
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
            .expect("spectral render");
        (left, right)
    }

    #[test]
    fn spectral_render_does_not_allocate_after_prepare() {
        let mut runtime = test_runtime(true);
        runtime.start(1, 0).expect("spectral runtime starts");
        let mut mono = vec![0.0; 64];
        let mut left = vec![0.0; 64];
        let mut right = vec![0.0; 64];
        let allocations = crate::test_allocator::count_allocations(|| {
            runtime
                .render(
                    64,
                    60,
                    0.0,
                    0.0,
                    48_000.0,
                    &targets_with_blur(0.0, 0.0, 0.02, 0.0),
                    &mut mono,
                    &mut left,
                    &mut right,
                )
                .expect("spectral render");
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn note_on_resets_scan_without_resetting_phase_when_disabled() {
        let mut runtime = test_runtime(false);
        runtime.start(1, 0).expect("spectral runtime starts");
        let _ = render(&mut runtime, 64, &targets(0.0, 0.0, 0.0));
        let phase = runtime.phase_left.clone();
        runtime.start(1, 0).expect("spectral runtime retriggers");
        assert_eq!(runtime.output_position, 0);
        assert!(runtime.scan_progress.abs() <= f64::EPSILON);
        assert_eq!(runtime.phase_left, phase);
    }

    #[test]
    fn position_and_freeze_change_the_source_frame_cursor() {
        let mut runtime = test_runtime(true);
        runtime.start(1, 0).expect("spectral runtime starts");
        let _ = render(&mut runtime, 64, &targets(0.5, 1.0, 0.0));
        assert!(runtime.scan_progress.abs() <= f64::EPSILON);
        assert_eq!(runtime.samples_until_next_frame, 192);
        assert!(!runtime.source_exhausted);
    }

    #[test]
    fn fractional_position_interpolates_adjacent_frames() {
        let runtime = test_runtime(true);
        let source = runtime.source.as_ref().expect("spectral source");
        let position = SpectralRuntime::source_frame_position(source, 0.53125)
            .expect("position remains in source");
        assert_eq!(position.lower, 8);
        assert_eq!(position.upper, 9);
        assert!((position.mix - 0.5).abs() <= 1.0e-6);
    }

    #[test]
    fn freeze_keeps_source_frame_but_advances_phase() {
        let mut runtime = test_runtime(true);
        runtime.start(1, 0).expect("spectral runtime starts");
        let _ = render(&mut runtime, 512, &targets(0.25, 1.0, 0.0));
        let phase_before = runtime.phase_left[9];
        let _ = render(&mut runtime, 256, &targets(0.25, 1.0, 0.0));
        let phase_after = runtime.phase_left[9];
        assert!((phase_after - phase_before).abs() > 1.0e-4);
        assert!(runtime.scan_progress.abs() <= f64::EPSILON);
    }

    #[test]
    fn blur_state_smooths_a_new_source_magnitude() {
        let mut runtime = test_runtime(true);
        let source = runtime.source.clone().expect("spectral source");
        let target_position = SpectralRuntime::source_frame_position(&source, 0.75)
            .expect("blur target remains in source");
        let target_index = source
            .index(0, target_position.lower, 9)
            .expect("target bin exists");
        let target_magnitude = source.magnitudes[target_index];
        runtime.start(1, 0).expect("spectral runtime starts");
        let _ = render(&mut runtime, 64, &targets_with_blur(0.0, 0.0, 0.02, 0.0));
        let initial_magnitude = runtime.mid_magnitudes[9];
        let _ = render(&mut runtime, 256, &targets_with_blur(0.75, 1.0, 0.02, 0.0));
        let smoothed_magnitude = runtime.mid_magnitudes[9];
        assert!((smoothed_magnitude - initial_magnitude).abs() > 1.0e-4);
        assert!((smoothed_magnitude - target_magnitude).abs() > 1.0e-4);
    }

    #[test]
    fn blur_tail_keeps_runtime_active_until_the_smoothed_state_decays() {
        let mut runtime = test_runtime(true);
        runtime.start(1, 0).expect("spectral runtime starts");
        let mut guard = 0;
        while !runtime.source_exhausted {
            let _ = render(&mut runtime, 128, &targets_with_blur(0.0, 0.0, 0.02, 0.0));
            guard += 1;
            assert!(guard < 100, "source did not reach its end");
        }
        assert!(!runtime.is_finished());
        let mut finished = false;
        for _ in 0..300 {
            let mut mono = vec![0.0; 128];
            let mut left = vec![0.0; 128];
            let mut right = vec![0.0; 128];
            finished = runtime
                .render(
                    128,
                    60,
                    0.0,
                    0.0,
                    48_000.0,
                    &targets_with_blur(0.0, 0.0, 0.02, 0.0),
                    &mut mono,
                    &mut left,
                    &mut right,
                )
                .expect("spectral blur tail render");
            if finished {
                break;
            }
        }
        assert!(finished, "blur tail did not drain");
    }

    #[test]
    fn stereo_phase_difference_is_preserved_by_the_lock() {
        let mut runtime = test_runtime_with(true, 1024, true, false);
        runtime.start(1, 0).expect("spectral runtime starts");
        let (left, right) = render(&mut runtime, 4_096, &targets(0.1, 0.0, 0.0));
        let difference = phase_at(&right[2_048..], 440.0) - phase_at(&left[2_048..], 440.0);
        let difference = (difference + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU)
            - std::f64::consts::PI;
        assert!(
            (difference - std::f64::consts::FRAC_PI_2).abs() < 0.2,
            "phase difference is {difference}"
        );
        assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));
    }

    #[allow(clippy::cast_precision_loss)]
    fn phase_at(samples: &[f32], frequency: f64) -> f64 {
        let mut real = 0.0_f64;
        let mut imaginary = 0.0_f64;
        for (index, sample) in samples.iter().enumerate() {
            let angle = std::f64::consts::TAU * frequency * index as f64 / 48_000.0;
            real += f64::from(*sample) * angle.cos();
            imaginary -= f64::from(*sample) * angle.sin();
        }
        imaginary.atan2(real)
    }
}
