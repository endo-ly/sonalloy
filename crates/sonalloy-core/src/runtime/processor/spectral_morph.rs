use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::compiler::spectral::{build_analysis_window, build_synthesis_window};
use crate::compiler::{
    CompiledSpectralMorphProcessor, SPECTRAL_MORPH_FFT_SIZE, SPECTRAL_MORPH_HOP_SIZE,
};
use crate::process::{ProcessError, ProcessSpec, ProcessorFailureKind};
use crate::runtime::external_audio::{ExternalAudioBlock, ExternalInputDelay};

use super::ValueSpan;

const INITIAL_ANALYSIS_START: i64 = -3 * 256;
const EXTERNAL_ENERGY_FLOOR: f32 = 1.0e-3;
const MAX_ENERGY_SCALE: f32 = 4.0;
const SCALE_SMOOTHING_SECONDS: f32 = 0.050;
const MAGNITUDE_FLOOR: f32 = 1.0e-7;

pub(crate) struct SpectralMorphRuntime {
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    analysis_window: Vec<f32>,
    synthesis_window: Vec<f32>,
    carrier_history: Vec<f32>,
    carrier_history_right: Vec<f32>,
    external_history: Vec<f32>,
    ola_left: Vec<f32>,
    ola_right: Vec<f32>,
    forward_input: Vec<f32>,
    carrier_spectrum: Vec<Complex<f32>>,
    carrier_spectrum_right: Vec<Complex<f32>>,
    external_spectrum: Vec<Complex<f32>>,
    inverse_spectrum: Vec<Complex<f32>>,
    inverse_spectrum_right: Vec<Complex<f32>>,
    inverse_output: Vec<f32>,
    forward_scratch: Vec<Complex<f32>>,
    inverse_scratch: Vec<Complex<f32>>,
    external_input: ExternalInputDelay,
    write_position: usize,
    frames_seen: usize,
    next_analysis_start: i64,
    smoothed_scale_left: f32,
    smoothed_scale_right: f32,
    scale_smoothing_coeff: f32,
}

impl SpectralMorphRuntime {
    pub(crate) fn new(compiled: &CompiledSpectralMorphProcessor, spec: ProcessSpec) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(SPECTRAL_MORPH_FFT_SIZE);
        let inverse = planner.plan_fft_inverse(SPECTRAL_MORPH_FFT_SIZE);
        Self::with_plans(
            &forward,
            &inverse,
            compiled.external_input_alignment_frames,
            spec.sample_rate,
        )
    }

    fn with_plans(
        forward: &Arc<dyn RealToComplex<f32>>,
        inverse: &Arc<dyn ComplexToReal<f32>>,
        external_input_alignment_frames: usize,
        sample_rate: f64,
    ) -> Self {
        let bin_count = SPECTRAL_MORPH_FFT_SIZE / 2 + 1;
        Self {
            forward: Arc::clone(forward),
            inverse: Arc::clone(inverse),
            analysis_window: build_analysis_window(SPECTRAL_MORPH_FFT_SIZE),
            synthesis_window: build_synthesis_window(
                SPECTRAL_MORPH_FFT_SIZE,
                SPECTRAL_MORPH_HOP_SIZE,
            ),
            carrier_history: vec![0.0; SPECTRAL_MORPH_FFT_SIZE],
            carrier_history_right: vec![0.0; SPECTRAL_MORPH_FFT_SIZE],
            external_history: vec![0.0; SPECTRAL_MORPH_FFT_SIZE],
            ola_left: vec![0.0; SPECTRAL_MORPH_FFT_SIZE * 4],
            ola_right: vec![0.0; SPECTRAL_MORPH_FFT_SIZE * 4],
            forward_input: vec![0.0; SPECTRAL_MORPH_FFT_SIZE],
            carrier_spectrum: forward.make_output_vec(),
            carrier_spectrum_right: forward.make_output_vec(),
            external_spectrum: forward.make_output_vec(),
            inverse_spectrum: vec![Complex::new(0.0, 0.0); bin_count],
            inverse_spectrum_right: vec![Complex::new(0.0, 0.0); bin_count],
            inverse_output: inverse.make_output_vec(),
            forward_scratch: forward.make_scratch_vec(),
            inverse_scratch: inverse.make_scratch_vec(),
            external_input: ExternalInputDelay::new(external_input_alignment_frames),
            write_position: 0,
            frames_seen: 0,
            next_analysis_start: INITIAL_ANALYSIS_START,
            smoothed_scale_left: 1.0,
            smoothed_scale_right: 1.0,
            #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
            scale_smoothing_coeff: (1.0
                - (-(SPECTRAL_MORPH_HOP_SIZE as f64)
                    / (f64::from(SCALE_SMOOTHING_SECONDS) * sample_rate))
                    .exp()) as f32,
        }
    }

    pub(crate) fn runtime_buffer_bytes_for_alignment(alignment_frames: usize) -> usize {
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(SPECTRAL_MORPH_FFT_SIZE);
        let inverse = planner.plan_fft_inverse(SPECTRAL_MORPH_FFT_SIZE);
        Self::with_plans(&forward, &inverse, alignment_frames, 48_000.0).runtime_buffer_bytes()
    }

    fn runtime_buffer_bytes(&self) -> usize {
        let float_bytes = [
            &self.analysis_window,
            &self.synthesis_window,
            &self.carrier_history,
            &self.carrier_history_right,
            &self.external_history,
            &self.ola_left,
            &self.ola_right,
            &self.forward_input,
            &self.inverse_output,
        ]
        .into_iter()
        .map(|buffer| buffer.capacity() * std::mem::size_of::<f32>())
        .sum::<usize>();
        let complex_bytes = [
            &self.carrier_spectrum,
            &self.carrier_spectrum_right,
            &self.external_spectrum,
            &self.inverse_spectrum,
            &self.inverse_spectrum_right,
            &self.forward_scratch,
            &self.inverse_scratch,
        ]
        .into_iter()
        .map(|buffer| buffer.capacity() * std::mem::size_of::<Complex<f32>>())
        .sum::<usize>();
        float_bytes + complex_bytes + self.external_input.buffer_bytes()
    }

    pub(crate) fn process(
        &mut self,
        morph: ValueSpan,
        output_gain_db: ValueSpan,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
            let (external_left, external_right) = self.external_input.next(external, index);
            self.carrier_history[self.write_position] = left[index];
            self.carrier_history_right[self.write_position] = right[index];
            self.external_history[self.write_position] =
                f32::midpoint(external_left, external_right);
            let analysis_end = self
                .next_analysis_start
                .checked_add(
                    i64::try_from(SPECTRAL_MORPH_FFT_SIZE)
                        .map_err(|_| ProcessError::FrameOverflow)?,
                )
                .ok_or(ProcessError::FrameOverflow)?;
            let available_frames = i64::try_from(self.frames_seen.saturating_add(1))
                .map_err(|_| ProcessError::FrameOverflow)?;
            if available_frames >= analysis_end {
                self.analyze_frame(self.next_analysis_start, morph.value_at(index, left.len()))?;
                self.next_analysis_start = self
                    .next_analysis_start
                    .checked_add(
                        i64::try_from(SPECTRAL_MORPH_HOP_SIZE)
                            .map_err(|_| ProcessError::FrameOverflow)?,
                    )
                    .ok_or(ProcessError::FrameOverflow)?;
            }
            let output_index = self.frames_seen % self.ola_left.len();
            let gain = db_to_linear(output_gain_db.value_at(index, left.len()));
            left[index] = self.ola_left[output_index] * gain;
            right[index] = self.ola_right[output_index] * gain;
            self.ola_left[output_index] = 0.0;
            self.ola_right[output_index] = 0.0;
            self.write_position = (self.write_position + 1) % SPECTRAL_MORPH_FFT_SIZE;
            self.frames_seen = self.frames_seen.saturating_add(1);
            if !gain.is_finite() || !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    fn analyze_frame(&mut self, start: i64, morph: f32) -> Result<(), ProcessError> {
        Self::forward_frame(
            &*self.forward,
            &mut self.forward_input,
            &mut self.forward_scratch,
            &self.analysis_window,
            &self.carrier_history,
            start,
            &mut self.carrier_spectrum,
        )?;
        Self::forward_frame(
            &*self.forward,
            &mut self.forward_input,
            &mut self.forward_scratch,
            &self.analysis_window,
            &self.carrier_history_right,
            start,
            &mut self.carrier_spectrum_right,
        )?;
        Self::forward_frame(
            &*self.forward,
            &mut self.forward_input,
            &mut self.forward_scratch,
            &self.analysis_window,
            &self.external_history,
            start,
            &mut self.external_spectrum,
        )?;
        let carrier_energy = spectrum_energy(&self.carrier_spectrum);
        let carrier_energy_right = spectrum_energy(&self.carrier_spectrum_right);
        let external_energy = spectrum_energy(&self.external_spectrum);
        let morph = morph.clamp(0.0, 1.0);
        let left_scale = frame_scale(
            carrier_energy,
            external_energy,
            &mut self.smoothed_scale_left,
            self.scale_smoothing_coeff,
        );
        let right_scale = frame_scale(
            carrier_energy_right,
            external_energy,
            &mut self.smoothed_scale_right,
            self.scale_smoothing_coeff,
        );
        synthesize_channel(
            &self.carrier_spectrum,
            &self.external_spectrum,
            &mut self.inverse_spectrum,
            morph,
            left_scale,
        );
        let output_start = usize::try_from(
            start
                .checked_add(
                    i64::try_from(SPECTRAL_MORPH_FFT_SIZE)
                        .map_err(|_| ProcessError::FrameOverflow)?,
                )
                .ok_or(ProcessError::FrameOverflow)?,
        )
        .map_err(|_| ProcessError::FrameOverflow)?;
        Self::inverse_frame(
            &*self.inverse,
            &mut self.inverse_spectrum,
            &mut self.inverse_output,
            &mut self.inverse_scratch,
            &self.synthesis_window,
            output_start,
            &mut self.ola_left,
        )?;
        synthesize_channel(
            &self.carrier_spectrum_right,
            &self.external_spectrum,
            &mut self.inverse_spectrum_right,
            morph,
            right_scale,
        );
        Self::inverse_frame(
            &*self.inverse,
            &mut self.inverse_spectrum_right,
            &mut self.inverse_output,
            &mut self.inverse_scratch,
            &self.synthesis_window,
            output_start,
            &mut self.ola_right,
        )?;
        Ok(())
    }

    fn forward_frame(
        forward: &dyn RealToComplex<f32>,
        input: &mut [f32],
        scratch: &mut [Complex<f32>],
        window: &[f32],
        history: &[f32],
        start: i64,
        spectrum: &mut [Complex<f32>],
    ) -> Result<(), ProcessError> {
        for index in 0..SPECTRAL_MORPH_FFT_SIZE {
            let source_frame = start
                .checked_add(i64::try_from(index).map_err(|_| ProcessError::FrameOverflow)?)
                .ok_or(ProcessError::FrameOverflow)?;
            input[index] = usize::try_from(source_frame)
                .ok()
                .map_or(0.0, |position| history[position % SPECTRAL_MORPH_FFT_SIZE])
                * window[index];
        }
        forward
            .process_with_scratch(input, spectrum, scratch)
            .map_err(|_| invalid_state())
    }

    fn inverse_frame(
        inverse: &dyn ComplexToReal<f32>,
        spectrum: &mut [Complex<f32>],
        output: &mut [f32],
        scratch: &mut [Complex<f32>],
        window: &[f32],
        output_start: usize,
        ola: &mut [f32],
    ) -> Result<(), ProcessError> {
        inverse
            .process_with_scratch(spectrum, output, scratch)
            .map_err(|_| invalid_state())?;
        for index in 0..SPECTRAL_MORPH_FFT_SIZE {
            let output_index = (output_start + index) % ola.len();
            #[allow(clippy::cast_precision_loss)]
            let sample = output[index] / SPECTRAL_MORPH_FFT_SIZE as f32;
            ola[output_index] += sample * window[index];
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.carrier_history.fill(0.0);
        self.carrier_history_right.fill(0.0);
        self.external_history.fill(0.0);
        self.ola_left.fill(0.0);
        self.ola_right.fill(0.0);
        self.forward_input.fill(0.0);
        self.carrier_spectrum.fill(Complex::new(0.0, 0.0));
        self.carrier_spectrum_right.fill(Complex::new(0.0, 0.0));
        self.external_spectrum.fill(Complex::new(0.0, 0.0));
        self.inverse_spectrum.fill(Complex::new(0.0, 0.0));
        self.inverse_spectrum_right.fill(Complex::new(0.0, 0.0));
        self.inverse_output.fill(0.0);
        self.forward_scratch.fill(Complex::new(0.0, 0.0));
        self.inverse_scratch.fill(Complex::new(0.0, 0.0));
        self.external_input.reset();
        self.write_position = 0;
        self.frames_seen = 0;
        self.next_analysis_start = INITIAL_ANALYSIS_START;
        self.smoothed_scale_left = 1.0;
        self.smoothed_scale_right = 1.0;
    }
}

fn db_to_linear(value: f32) -> f32 {
    10.0_f32.powf(value / 20.0)
}

fn synthesize_channel(
    carrier: &[Complex<f32>],
    external: &[Complex<f32>],
    output: &mut [Complex<f32>],
    morph: f32,
    external_scale: f32,
) {
    let bin_count = output.len();
    for (index, ((carrier, external), output)) in
        carrier.iter().zip(external).zip(output).enumerate()
    {
        *output = morph_spectrum_value(*carrier, *external, morph, external_scale);
        clear_real_fft_imaginary_bin(output, index, bin_count);
    }
}

fn morph_spectrum_value(
    carrier: Complex<f32>,
    external: Complex<f32>,
    morph: f32,
    external_scale: f32,
) -> Complex<f32> {
    let carrier_magnitude = carrier.norm();
    let external_magnitude = external.norm() * external_scale;
    let magnitude = if carrier_magnitude <= MAGNITUDE_FLOOR && external_magnitude <= MAGNITUDE_FLOOR
    {
        0.0
    } else {
        ((1.0 - morph) * carrier_magnitude.max(MAGNITUDE_FLOOR).ln()
            + morph * external_magnitude.max(MAGNITUDE_FLOOR).ln())
        .exp()
    };

    let carrier_unit = if carrier_magnitude > MAGNITUDE_FLOOR {
        (
            carrier.re / carrier_magnitude,
            carrier.im / carrier_magnitude,
        )
    } else {
        (0.0, 0.0)
    };
    let raw_external_magnitude = external.norm();
    let external_unit = if raw_external_magnitude > MAGNITUDE_FLOOR {
        (
            external.re / raw_external_magnitude,
            external.im / raw_external_magnitude,
        )
    } else {
        (1.0, 0.0)
    };
    let relative_carrier =
        carrier_magnitude / (carrier_magnitude + 0.05 * external_magnitude + MAGNITUDE_FLOOR);
    let external_weight = morph * (1.0 - relative_carrier);
    let vector_real = (1.0 - external_weight) * carrier_unit.0 + external_weight * external_unit.0;
    let vector_imaginary =
        (1.0 - external_weight) * carrier_unit.1 + external_weight * external_unit.1;
    let vector_magnitude = vector_real.hypot(vector_imaginary);
    let unit = if vector_magnitude > 1.0e-6 {
        (
            vector_real / vector_magnitude,
            vector_imaginary / vector_magnitude,
        )
    } else {
        external_unit
    };
    Complex::new(magnitude * unit.0, magnitude * unit.1)
}

fn frame_scale(
    carrier_energy: f32,
    external_energy: f32,
    smoothed_scale: &mut f32,
    scale_smoothing_coeff: f32,
) -> f32 {
    let external_square = external_energy * external_energy;
    let floor_square = EXTERNAL_ENERGY_FLOOR * EXTERNAL_ENERGY_FLOOR;
    let external_gate = external_square / (external_square + floor_square);
    let target_scale = (carrier_energy / (external_square + floor_square).sqrt() * external_gate)
        .min(MAX_ENERGY_SCALE);
    *smoothed_scale += scale_smoothing_coeff * (target_scale - *smoothed_scale);
    *smoothed_scale
}

fn spectrum_energy(spectrum: &[Complex<f32>]) -> f32 {
    spectrum
        .iter()
        .map(Complex::norm_sqr)
        .sum::<f32>()
        .sqrt()
        .max(1.0e-9)
}

fn clear_real_fft_imaginary_bin(value: &mut Complex<f32>, index: usize, bin_count: usize) {
    if index == 0 || index + 1 == bin_count {
        value.im = 0.0;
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
    use super::{SpectralMorphRuntime, morph_spectrum_value};
    use crate::compiler::{CompiledSpectralMorphParameters, CompiledSpectralMorphProcessor};
    use crate::parameter::ParameterHandle;
    use crate::process::ProcessSpec;
    use crate::runtime::external_audio::ExternalAudioBlock;
    use crate::runtime::modulation::ValueSpan;
    use realfft::num_complex::Complex;

    fn compiled() -> CompiledSpectralMorphProcessor {
        CompiledSpectralMorphProcessor {
            parameters: CompiledSpectralMorphParameters {
                morph: ParameterHandle::new(0),
                output_gain_db: ParameterHandle::new(1),
            },
            external_input_alignment_frames: 0,
        }
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    #[test]
    fn midpoint_morph_uses_the_geometric_magnitude() {
        let output = morph_spectrum_value(Complex::new(4.0, 0.0), Complex::new(1.0, 0.0), 0.5, 1.0);
        assert!((output.norm() - 2.0).abs() < 1.0e-5);
    }

    #[test]
    fn silent_carrier_bin_takes_the_external_phase() {
        let output = morph_spectrum_value(Complex::new(0.0, 0.0), Complex::new(0.0, 2.0), 1.0, 1.0);
        assert!(output.re.abs() < 1.0e-6);
        assert!((output.im - 2.0).abs() < 1.0e-5);
    }

    #[test]
    fn near_silent_external_input_does_not_amplify_the_noise_floor() {
        let output =
            morph_spectrum_value(Complex::new(1.0, 0.0), Complex::new(1.0e-8, 0.0), 1.0, 1.0);
        assert!(output.norm() < 1.0e-4, "output {}", output.norm());
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        let mut runtime = SpectralMorphRuntime::new(&compiled(), spec);
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        let external_left = vec![0.25; 512];
        let external_right = vec![0.25; 512];
        let external = [external_left.as_slice(), external_right.as_slice()];
        runtime
            .process(
                span(0.5),
                span(0.0),
                ExternalAudioBlock::new(&external),
                &mut left,
                &mut right,
            )
            .expect("spectral morph processes");
        let allocations = crate::test_allocator::count_allocations(|| {
            runtime
                .process(
                    span(0.5),
                    span(0.0),
                    ExternalAudioBlock::new(&external),
                    &mut left,
                    &mut right,
                )
                .expect("realtime spectral morph processes");
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let spec = ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid spec");
        let external: Vec<f32> = (0..4_096)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 330.0 * index as f32 / 48_000.0;
                phase.sin()
            })
            .collect();
        let mut whole = SpectralMorphRuntime::new(&compiled(), spec);
        let mut whole_left = vec![0.25; 4_096];
        let mut whole_right = vec![0.25; 4_096];
        whole
            .process(
                span(0.5),
                span(0.25),
                ExternalAudioBlock::new(&[&external, &external]),
                &mut whole_left,
                &mut whole_right,
            )
            .expect("spectral morph processes");

        for chunk in [1, 17, 32, 256] {
            let mut split = SpectralMorphRuntime::new(&compiled(), spec);
            let mut split_left = vec![0.25; 4_096];
            let mut split_right = vec![0.25; 4_096];
            for (index, (left, right)) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
                .enumerate()
            {
                let start = index * chunk;
                let end = start + left.len();
                split
                    .process(
                        span(0.5),
                        span(0.25),
                        ExternalAudioBlock::new(&[&external[start..end], &external[start..end]]),
                        left,
                        right,
                    )
                    .expect("split spectral morph processes");
            }
            assert!(
                whole_left
                    .iter()
                    .zip(&split_left)
                    .chain(whole_right.iter().zip(&split_right))
                    .all(|(whole, split)| (whole - split).abs() < 1.0e-6),
                "chunk {chunk} differs"
            );
        }

        whole.reset();
        let mut reset_left = vec![0.25; 4_096];
        let mut reset_right = vec![0.25; 4_096];
        whole
            .process(
                span(0.5),
                span(0.25),
                ExternalAudioBlock::new(&[&external, &external]),
                &mut reset_left,
                &mut reset_right,
            )
            .expect("reset spectral morph processes");
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }
}
