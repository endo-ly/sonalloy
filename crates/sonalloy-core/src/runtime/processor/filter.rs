use crate::compiler::GeneratorOutputMode;
use crate::definition::FilterModeDefinition;
use crate::process::{ProcessError, ProcessorFailureKind};

use super::super::dsp::{SvfCoefficients, SvfFilter, SvfMode};
use super::ValueSpan;

const MIN_Q_DENOMINATOR: f32 = 0.025;

/// Engine-rate wrapper around one stereo Cytomic SVF pair.
pub(crate) struct SvfProcessorRuntime {
    sample_rate: f64,
    mode: SvfMode,
    left: SvfFilter,
    right: Option<SvfFilter>,
}

impl SvfProcessorRuntime {
    /// Create a filter with cleared integrator state.
    pub(crate) fn new(
        sample_rate: f64,
        mode: FilterModeDefinition,
        output_mode: GeneratorOutputMode,
    ) -> Self {
        Self {
            sample_rate,
            mode: svf_mode(mode),
            left: SvfFilter::default(),
            right: matches!(output_mode, GeneratorOutputMode::Stereo).then(SvfFilter::default),
        }
    }

    /// Process one mono buffer.
    pub(crate) fn process_mono(
        &mut self,
        cutoff: ValueSpan,
        resonance: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let mut coefficients =
            CoefficientResolver::new(self.sample_rate, self.mode, cutoff, resonance, buffer.len())?;
        for sample in buffer {
            let current = coefficients.next()?;
            *sample = self.left.process_with_coeffs(*sample, &current);
            if !sample.is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    /// Process a stereo pair with coefficients shared between channels.
    pub(crate) fn process_stereo(
        &mut self,
        cutoff: ValueSpan,
        resonance: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        let Some(right_filter) = self.right.as_mut() else {
            return Err(invalid_state());
        };
        let frames = left.len();
        let mut coefficients =
            CoefficientResolver::new(self.sample_rate, self.mode, cutoff, resonance, frames)?;
        for index in 0..frames {
            let current = coefficients.next()?;
            left[index] = self.left.process_with_coeffs(left[index], &current);
            right[index] = right_filter.process_with_coeffs(right[index], &current);
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    /// Clear the integrator state of every channel.
    pub(crate) fn reset(&mut self) {
        self.left.reset();
        if let Some(right) = self.right.as_mut() {
            right.reset();
        }
    }
}

fn svf_mode(mode: FilterModeDefinition) -> SvfMode {
    match mode {
        FilterModeDefinition::LowPass => SvfMode::LowPass,
        FilterModeDefinition::HighPass => SvfMode::HighPass,
        FilterModeDefinition::BandPass => SvfMode::BandPass,
        FilterModeDefinition::Notch => SvfMode::Notch,
    }
}

struct CoefficientResolver {
    sample_rate: f64,
    mode: SvfMode,
    cutoff: ValueSpan,
    resonance: ValueSpan,
    frames: usize,
    constant: Option<SvfCoefficients>,
    index: usize,
}

impl CoefficientResolver {
    fn new(
        sample_rate: f64,
        mode: SvfMode,
        cutoff: ValueSpan,
        resonance: ValueSpan,
        frames: usize,
    ) -> Result<Self, ProcessError> {
        let constant = if cutoff.is_constant() && resonance.is_constant() {
            Some(coefficients(
                sample_rate,
                mode,
                cutoff.start,
                resonance.start,
            )?)
        } else {
            None
        };
        Ok(Self {
            sample_rate,
            mode,
            cutoff,
            resonance,
            frames,
            constant,
            index: 0,
        })
    }

    fn next(&mut self) -> Result<SvfCoefficients, ProcessError> {
        let coefficients = match self.constant {
            Some(coefficients) => coefficients,
            None => coefficients(
                self.sample_rate,
                self.mode,
                self.cutoff.value_at(self.index, self.frames),
                self.resonance.value_at(self.index, self.frames),
            )?,
        };
        self.index += 1;
        Ok(coefficients)
    }
}

fn coefficients(
    sample_rate: f64,
    mode: SvfMode,
    cutoff_hz: f32,
    resonance: f32,
) -> Result<SvfCoefficients, ProcessError> {
    if !cutoff_hz.is_finite() || !resonance.is_finite() {
        return Err(non_finite());
    }
    if cutoff_hz <= 0.0 || !(0.0..=1.0).contains(&resonance) {
        return Err(ProcessError::ProcessorFailure {
            kind: ProcessorFailureKind::InvalidInput,
        });
    }
    let q = q_for_resonance(resonance);
    Ok(SvfCoefficients::compute(
        sample_rate,
        mode,
        cutoff_hz,
        q,
        0.0,
    ))
}

fn q_for_resonance(resonance: f32) -> f32 {
    1.0 / (std::f32::consts::SQRT_2 * (1.0 - resonance).powf(1.5)).max(MIN_Q_DENOMINATOR)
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
    use super::{SvfProcessorRuntime, q_for_resonance};
    use crate::compiler::GeneratorOutputMode;
    use crate::definition::FilterModeDefinition;
    use crate::runtime::modulation::ValueSpan;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn runtime() -> SvfProcessorRuntime {
        SvfProcessorRuntime::new(
            48_000.0,
            FilterModeDefinition::LowPass,
            GeneratorOutputMode::Mono,
        )
    }

    fn input(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 440.0 * index as f32 / 48_000.0;
                0.5 * phase.sin()
            })
            .collect()
    }

    #[test]
    fn resonance_maps_from_butterworth_to_high_q() {
        assert!((q_for_resonance(0.0) - std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-6);
        assert!((q_for_resonance(1.0) - 40.0).abs() < 1.0e-3);
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let source = input(128);
        let mut whole_runtime = runtime();
        let mut whole = source.clone();
        whole_runtime
            .process_mono(span(2_000.0), span(0.6), &mut whole)
            .expect("whole block processes");

        let mut split_runtime = runtime();
        let mut split = source.clone();
        let mut offset = 0;
        for chunk in [1_usize, 7, 32] {
            let end = (offset + chunk).min(split.len());
            split_runtime
                .process_mono(span(2_000.0), span(0.6), &mut split[offset..end])
                .expect("split block processes");
            offset = end;
        }
        split_runtime
            .process_mono(span(2_000.0), span(0.6), &mut split[offset..])
            .expect("last split block processes");
        assert!(
            whole
                .iter()
                .zip(&split)
                .all(|(expected, actual)| (expected - actual).abs() < 1.0e-6)
        );

        whole_runtime.reset();
        let mut repeated = source;
        whole_runtime
            .process_mono(span(2_000.0), span(0.6), &mut repeated)
            .expect("reset block processes");
        assert!(
            whole
                .iter()
                .zip(&repeated)
                .all(|(expected, actual)| expected.to_bits() == actual.to_bits())
        );
    }

    #[test]
    fn ramped_cutoff_is_independent_of_span_partitioning() {
        let source = input(64);
        let mut whole_runtime = runtime();
        let mut whole = source.clone();
        whole_runtime
            .process_mono(
                ValueSpan::geometric(200.0, 8_000.0),
                ValueSpan::linear(0.1, 0.7),
                &mut whole,
            )
            .expect("whole ramp processes");

        let midpoint = 200.0_f32 * (8_000.0_f32 / 200.0).sqrt();
        let resonance_midpoint = 0.4;
        let mut split_runtime = runtime();
        let mut split = source;
        split_runtime
            .process_mono(
                ValueSpan::geometric(200.0, midpoint),
                ValueSpan::linear(0.1, resonance_midpoint),
                &mut split[..32],
            )
            .expect("first ramp half processes");
        split_runtime
            .process_mono(
                ValueSpan::geometric(midpoint, 8_000.0),
                ValueSpan::linear(resonance_midpoint, 0.7),
                &mut split[32..],
            )
            .expect("second ramp half processes");
        assert!(
            whole
                .iter()
                .zip(&split)
                .all(|(expected, actual)| (expected - actual).abs() < 1.0e-6)
        );
    }

    #[test]
    fn stereo_processing_matches_independent_mono_processing() {
        let source = input(64);
        let mut reversed = source.clone();
        reversed.reverse();
        let cutoff = ValueSpan::geometric(500.0, 4_000.0);
        let resonance = ValueSpan::linear(0.2, 0.7);
        let mono = |samples: &[f32]| {
            let mut runtime = SvfProcessorRuntime::new(
                48_000.0,
                FilterModeDefinition::BandPass,
                GeneratorOutputMode::Mono,
            );
            let mut output = samples.to_vec();
            runtime
                .process_mono(cutoff, resonance, &mut output)
                .expect("mono block processes");
            output
        };
        let mono_source = mono(&source);
        let mono_reversed = mono(&reversed);

        let mut stereo = SvfProcessorRuntime::new(
            48_000.0,
            FilterModeDefinition::BandPass,
            GeneratorOutputMode::Stereo,
        );
        let mut left = source.clone();
        let mut right = source.clone();
        stereo
            .process_stereo(cutoff, resonance, &mut left, &mut right)
            .expect("stereo block processes");
        assert_eq!(left, mono_source);
        assert_eq!(right, mono_source);

        let mut stereo = SvfProcessorRuntime::new(
            48_000.0,
            FilterModeDefinition::BandPass,
            GeneratorOutputMode::Stereo,
        );
        let mut left = source;
        let mut right = reversed;
        stereo
            .process_stereo(cutoff, resonance, &mut left, &mut right)
            .expect("independent stereo block processes");
        assert_eq!(left, mono_source);
        assert_eq!(right, mono_reversed);
    }
}
