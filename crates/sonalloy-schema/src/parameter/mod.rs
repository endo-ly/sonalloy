mod catalog;
pub mod generator;

pub use catalog::ParameterCatalog;

/// Deterministic identity for a compiled parameter catalog.
pub type ParameterCatalogRevision = u64;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::generator::OPERATOR_PARAMETER_SUFFIXES;

/// Dense reference to a parameter in one compiled instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct ParameterHandle(usize);

impl ParameterHandle {
    /// Construct a handle from its dense catalog index.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Return the dense catalog index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Owner of a parameter in the Definition structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterOwner {
    /// A shared value belonging to a Definition layer.
    Layer { definition_index: usize },
    /// A continuous value belonging to a layer generator.
    LayerGenerator { definition_index: usize },
    /// A value belonging to a layer processor.
    LayerProcessor {
        /// Original Definition layer index.
        definition_index: usize,
        /// Processor index within the layer chain.
        processor_index: usize,
    },
    /// A value belonging to a voice processor.
    VoiceProcessor {
        /// Processor index within the voice chain.
        processor_index: usize,
    },
    /// A value belonging to a global processor.
    GlobalProcessor {
        /// Processor index within the global chain.
        processor_index: usize,
    },
    /// A normalized instrument macro.
    Macro {
        /// Definition macro index.
        macro_index: usize,
    },
    /// A normalized vector axis.
    VectorAxis {
        /// Definition vector index.
        vector_index: usize,
        /// Axis represented by the parameter.
        axis: VectorAxis,
    },
}

/// Axis represented by a vector parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorAxis {
    /// Two-way position axis.
    Position,
    /// Four-way horizontal axis.
    X,
    /// Four-way vertical axis.
    Y,
}

/// Native unit exposed by the parameter contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterUnit {
    /// Gain in decibels.
    Decibels,
    /// Constant-power pan position.
    Pan,
    /// Tuning offset in cents.
    Cents,
    /// Frequency in hertz.
    Hertz,
    /// A frequency ratio.
    Ratio,
    /// A duration in seconds.
    Seconds,
    /// A rate expressed per second.
    PerSecond,
    /// A unitless synthesis index.
    Index,
    /// Spectral tilt in decibels per octave.
    DecibelsPerOctave,
    /// A unitless value in the inclusive zero-to-one range.
    Normalized,
}

/// Mapping used by normalized control values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterScale {
    /// Uniform spacing in native units.
    Linear,
    /// Linear control mapping whose native values may extend beyond the control interval.
    LinearUnbounded,
    /// Uniform spacing in base-two logarithmic units.
    Log2,
}

/// Unit used to express a signed modulation depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModulationUnit {
    /// Gain change in decibels.
    Decibels,
    /// Constant-power pan change.
    Pan,
    /// Tuning change in cents.
    Cents,
    /// Additive frequency change in hertz.
    Hertz,
    /// Additive duration change in seconds.
    Seconds,
    /// Additive rate change per second.
    PerSecond,
    /// Additive synthesis index change.
    Index,
    /// Spectral tilt change in decibels per octave.
    DecibelsPerOctave,
    /// Additive change in a normalized parameter.
    Normalized,
    /// Base-two logarithmic change.
    Octaves,
}

/// Error returned when a parameter value cannot be represented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ParameterValueError {
    /// A native or normalized value was not finite.
    #[error("parameter value must be finite")]
    NonFinite,
    /// A value was outside the descriptor range.
    #[error("parameter value is outside its range")]
    OutOfRange,
}

/// Immutable metadata and range contract for one continuous parameter.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParameterDescriptor {
    /// Canonical stable identifier.
    pub id: String,
    /// Definition owner.
    pub owner: ParameterOwner,
    /// Native unit.
    pub unit: ParameterUnit,
    /// Normalized mapping.
    pub scale: ParameterScale,
    /// Native value mapped to control zero; a hard minimum except for `LinearUnbounded`.
    pub min: f32,
    /// Native value mapped to control one; a hard maximum except for `LinearUnbounded`.
    pub max: f32,
    /// Native default copied from the Definition.
    pub default: f32,
    /// Base-value smoothing duration in seconds.
    pub smoothing_seconds: f32,
}

impl ParameterDescriptor {
    /// Return the native unit used by modulation routes targeting this parameter.
    ///
    /// # Panics
    ///
    /// Panics when a descriptor contains a unit and scale combination that is not part of the
    /// parameter contract.
    #[must_use]
    pub fn modulation_unit(&self) -> ModulationUnit {
        match self.unit {
            ParameterUnit::Decibels if self.scale == ParameterScale::Linear => {
                ModulationUnit::Decibels
            }
            ParameterUnit::Pan if self.scale == ParameterScale::Linear => ModulationUnit::Pan,
            ParameterUnit::Cents
                if matches!(
                    self.scale,
                    ParameterScale::Linear | ParameterScale::LinearUnbounded
                ) =>
            {
                ModulationUnit::Cents
            }
            ParameterUnit::Hertz => match self.scale {
                ParameterScale::Linear | ParameterScale::LinearUnbounded => ModulationUnit::Hertz,
                ParameterScale::Log2 => ModulationUnit::Octaves,
            },
            ParameterUnit::Ratio if self.scale == ParameterScale::Log2 => ModulationUnit::Octaves,
            ParameterUnit::Seconds => match self.scale {
                ParameterScale::Linear | ParameterScale::LinearUnbounded => ModulationUnit::Seconds,
                ParameterScale::Log2 => ModulationUnit::Octaves,
            },
            ParameterUnit::PerSecond => match self.scale {
                ParameterScale::Linear | ParameterScale::LinearUnbounded => {
                    ModulationUnit::PerSecond
                }
                ParameterScale::Log2 => ModulationUnit::Octaves,
            },
            ParameterUnit::Index if self.scale == ParameterScale::Linear => ModulationUnit::Index,
            ParameterUnit::DecibelsPerOctave if self.scale == ParameterScale::Linear => {
                ModulationUnit::DecibelsPerOctave
            }
            ParameterUnit::Normalized if self.scale == ParameterScale::Linear => {
                ModulationUnit::Normalized
            }
            unit => panic!(
                "unsupported parameter unit/scale combination: {unit:?}/{:?}",
                self.scale
            ),
        }
    }

    /// Return the greatest finite modulation depth allowed by this parameter's contract.
    #[must_use]
    pub fn max_modulation_depth(&self) -> f32 {
        match self.scale {
            ParameterScale::Linear => self.max - self.min,
            ParameterScale::LinearUnbounded => f32::MAX,
            ParameterScale::Log2 => (self.max / self.min).log2(),
        }
    }

    /// Convert a native value to normalized form.
    ///
    /// # Errors
    ///
    /// Returns an error for non-finite input or values outside a bounded native domain.
    pub fn normalize(&self, native: f32) -> Result<f32, ParameterValueError> {
        if !native.is_finite() {
            return Err(ParameterValueError::NonFinite);
        }
        if self.scale != ParameterScale::LinearUnbounded && !(self.min..=self.max).contains(&native)
        {
            return Err(ParameterValueError::OutOfRange);
        }
        let normalized = match self.scale {
            ParameterScale::Linear | ParameterScale::LinearUnbounded => {
                (native - self.min) / (self.max - self.min)
            }
            ParameterScale::Log2 => (native / self.min).log2() / (self.max / self.min).log2(),
        };
        if normalized.is_finite() {
            Ok(normalized)
        } else {
            Err(ParameterValueError::NonFinite)
        }
    }

    /// Convert a normalized value to native form.
    ///
    /// # Errors
    ///
    /// Returns an error for non-finite input or values outside a bounded control interval.
    pub fn denormalize(&self, normalized: f32) -> Result<f32, ParameterValueError> {
        if !normalized.is_finite() {
            return Err(ParameterValueError::NonFinite);
        }
        if self.scale != ParameterScale::LinearUnbounded && !(0.0..=1.0).contains(&normalized) {
            return Err(ParameterValueError::OutOfRange);
        }
        let native = match self.scale {
            ParameterScale::Linear | ParameterScale::LinearUnbounded => {
                self.min + normalized * (self.max - self.min)
            }
            ParameterScale::Log2 => {
                self.min * 2.0_f32.powf(normalized * (self.max / self.min).log2())
            }
        };
        if native.is_finite() {
            Ok(native)
        } else {
            Err(ParameterValueError::NonFinite)
        }
    }
}

/// Build a canonical layer parameter identifier.
#[must_use]
pub fn layer_parameter_id(layer_id: &str, parameter: &str) -> String {
    format!("layer.{layer_id}.{parameter}")
}

/// Build a canonical layer generator parameter identifier.
#[must_use]
pub fn layer_generator_parameter_id(layer_id: &str, parameter: &str) -> String {
    format!("layer.{layer_id}.generator.{parameter}")
}

/// Build a canonical layer processor parameter identifier.
#[must_use]
pub fn layer_processor_parameter_id(layer_id: &str, processor_id: &str, parameter: &str) -> String {
    format!("layer.{layer_id}.processor.{processor_id}.{parameter}")
}

/// Build a canonical voice processor parameter identifier.
#[must_use]
pub fn voice_processor_parameter_id(processor_id: &str, parameter: &str) -> String {
    format!("voice.processor.{processor_id}.{parameter}")
}

/// Build a canonical global processor parameter identifier.
#[must_use]
pub fn global_processor_parameter_id(processor_id: &str, parameter: &str) -> String {
    format!("global.processor.{processor_id}.{parameter}")
}

/// Check the identifier grammar used by Definition components.
#[must_use]
pub(crate) fn is_component_id(value: &str) -> bool {
    if !(1..=64).contains(&value.len()) {
        return false;
    }
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

/// Check the canonical parameter identifier grammar used by modulation routes.
#[must_use]
pub(crate) fn is_parameter_id(value: &str) -> bool {
    let parts: Vec<_> = value.split('.').collect();
    match parts.as_slice() {
        ["layer", layer_id, parameter] => {
            is_component_id(layer_id) && matches!(*parameter, "gain" | "pan" | "tuning")
        }
        ["layer", layer_id, "processor", processor_id, parameter] => {
            is_component_id(layer_id)
                && is_component_id(processor_id)
                && is_processor_parameter(parameter)
        }
        ["layer", layer_id, "generator", parameter] => {
            is_component_id(layer_id) && generator::is_suffix(parameter)
        }
        [
            "layer",
            layer_id,
            "generator",
            "operator",
            operator,
            parameter,
        ] => {
            is_component_id(layer_id)
                && matches!(*operator, "1" | "2" | "3" | "4")
                && is_operator_parameter(parameter)
        }
        ["voice" | "global", "processor", processor_id, parameter] => {
            is_component_id(processor_id) && is_processor_parameter(parameter)
        }
        ["macro", macro_id] => is_component_id(macro_id),
        ["vector", vector_id, axis] => {
            is_component_id(vector_id) && matches!(*axis, "position" | "x" | "y")
        }
        _ => false,
    }
}

fn is_processor_parameter(value: &str) -> bool {
    matches!(
        value,
        "cutoff"
            | "resonance"
            | "drive"
            | "amount"
            | "mix"
            | "feedback"
            | "decay"
            | "damping"
            | "width"
            | "low_gain_db"
            | "low_q"
            | "mid_gain_db"
            | "high_gain_db"
            | "high_q"
            | "frequency_hz"
            | "shift_hz"
            | "gain_db"
            | "decay_seconds"
            | "bit_depth"
            | "sample_rate_ratio"
            | "rate_hz"
            | "depth"
            | "threshold_db"
            | "range_db"
            | "vowel_position"
            | "formant_shift"
            | "throat"
            | "attack"
            | "sustain"
            | "ratio"
            | "makeup_gain_db"
            | "ceiling_db"
            | "input_gain_db"
            | "modulator_gain_db"
            | "output_gain_db"
            | "floor_db"
            | "morph"
    )
}

fn is_operator_parameter(value: &str) -> bool {
    OPERATOR_PARAMETER_SUFFIXES.contains(&value)
}

/// Built-in source identifiers accepted by routes.
pub const BUILTIN_SOURCE_IDS: &[&str] = &[
    "velocity",
    "key_tracking",
    "pitch_bend",
    "mod_wheel",
    "aftertouch",
    "transport_beat_phase",
    "transport_bar_phase",
];

#[cfg(test)]
mod tests {
    use super::{
        ModulationUnit, ParameterCatalog, ParameterDescriptor, ParameterOwner, ParameterScale,
        ParameterUnit,
    };
    use crate::definition::ProcessorDefinition;
    use crate::definition::tests::definition;
    use crate::parameter::is_parameter_id;

    #[test]
    fn linear_and_logarithmic_mappings_round_trip() {
        let linear = ParameterDescriptor {
            id: "pan".to_owned(),
            owner: ParameterOwner::Layer {
                definition_index: 0,
            },
            unit: ParameterUnit::Pan,
            scale: ParameterScale::Linear,
            min: -1.0,
            max: 1.0,
            default: 0.0,
            smoothing_seconds: 0.0,
        };
        assert!((linear.normalize(0.0).expect("normalizes") - 0.5).abs() < 1.0e-6);
        assert!((linear.denormalize(0.5).expect("denormalizes")).abs() < 1.0e-6);

        let log = ParameterDescriptor {
            id: "cutoff".to_owned(),
            owner: ParameterOwner::Layer {
                definition_index: 0,
            },
            unit: ParameterUnit::Hertz,
            scale: ParameterScale::Log2,
            min: 20.0,
            max: 20_000.0,
            default: 1_000.0,
            smoothing_seconds: 0.0,
        };
        let normalized = log.normalize(1_000.0).expect("normalizes");
        assert!((log.denormalize(normalized).expect("denormalizes") - 1_000.0).abs() < 0.01);
    }

    #[test]
    fn modulation_contract_reports_target_units_and_limits() {
        let mut source = definition();
        source.voice_processors.push(ProcessorDefinition::Filter(
            crate::definition::FilterProcessorDefinition {
                id: "tone".to_owned(),
                mode: crate::definition::FilterModeDefinition::LowPass,
                cutoff_hz: 1_000.0,
                resonance: 0.2,
            },
        ));
        let catalog = ParameterCatalog::from_definition(&source);

        let tuning = catalog
            .parameters()
            .iter()
            .find(|parameter| parameter.id == "layer.body.tuning")
            .expect("layer tuning descriptor");
        assert_eq!(tuning.modulation_unit(), ModulationUnit::Cents);
        assert!((tuning.max_modulation_depth() - f32::MAX).abs() < f32::EPSILON);
        for native in [-4_800.0, 4_800.0] {
            let control = tuning.normalize(native).expect("wide pitch normalizes");
            assert!(!(0.0..=1.0).contains(&control));
            assert!(
                (tuning
                    .denormalize(control)
                    .expect("wide pitch denormalizes")
                    - native)
                    .abs()
                    < 0.001
            );
        }
        assert!(tuning.normalize(f32::NAN).is_err());
        assert!(tuning.denormalize(f32::INFINITY).is_err());

        let cutoff = catalog
            .parameters()
            .iter()
            .find(|parameter| parameter.id == "voice.processor.tone.cutoff")
            .expect("filter cutoff descriptor");
        assert_eq!(cutoff.modulation_unit(), ModulationUnit::Octaves);
        assert!((cutoff.max_modulation_depth() - 1_000.0_f32.log2()).abs() < 1.0e-6);

        let resonance = catalog
            .parameters()
            .iter()
            .find(|parameter| parameter.id == "voice.processor.tone.resonance")
            .expect("filter resonance descriptor");
        assert_eq!(resonance.modulation_unit(), ModulationUnit::Normalized);
        assert!((resonance.max_modulation_depth() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn logarithmic_duration_and_rate_use_octave_depth() {
        let descriptor = |unit, min, max| ParameterDescriptor {
            id: "test".to_owned(),
            owner: ParameterOwner::Layer {
                definition_index: 0,
            },
            unit,
            scale: ParameterScale::Log2,
            min,
            max,
            default: min,
            smoothing_seconds: 0.0,
        };

        let seconds = descriptor(ParameterUnit::Seconds, 0.01, 4.0);
        assert_eq!(seconds.modulation_unit(), ModulationUnit::Octaves);
        assert!((seconds.max_modulation_depth() - 400.0_f32.log2()).abs() < 1.0e-6);

        let rate = descriptor(ParameterUnit::PerSecond, 1.0, 256.0);
        assert_eq!(rate.modulation_unit(), ModulationUnit::Octaves);
        assert!((rate.max_modulation_depth() - 8.0).abs() < 1.0e-6);
    }

    #[test]
    fn feedback_and_decay_descriptors_bound_dynamic_values() {
        let mut source = definition();
        source.global_processors = vec![
            ProcessorDefinition::Delay(crate::definition::DelayProcessorDefinition {
                id: "echo".to_owned(),
                time: crate::definition::DelayTimeDefinition {
                    value: 0.25,
                    unit: crate::definition::DelayTimeUnit::Seconds,
                },
                feedback_mode: crate::definition::DelayFeedbackMode::Stereo,
                feedback: 0.5,
                taps: vec![],
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.5,
            }),
            ProcessorDefinition::Reverb(crate::definition::ReverbProcessorDefinition {
                id: "space".to_owned(),
                pre_delay_seconds: 0.02,
                decay: 0.5,
                damping: 0.2,
                width: 1.0,
                topology: crate::definition::ReverbTopology::Plate,
                low_cut_hz: 100.0,
                early_reflections_mix: 0.25,
                mix: 0.3,
            }),
        ];
        let catalog = ParameterCatalog::from_definition(&source);

        let delay_feedback = catalog
            .parameters()
            .iter()
            .find(|parameter| parameter.id == "global.processor.echo.feedback")
            .expect("delay feedback descriptor");
        let reverb_decay = catalog
            .parameters()
            .iter()
            .find(|parameter| parameter.id == "global.processor.space.decay")
            .expect("reverb decay descriptor");

        assert!((delay_feedback.max - 0.95).abs() < f32::EPSILON);
        assert!((reverb_decay.max - 0.98).abs() < f32::EPSILON);
        assert!((delay_feedback.denormalize(1.0).expect("delay max") - 0.95).abs() < f32::EPSILON);
        assert!((reverb_decay.denormalize(1.0).expect("reverb max") - 0.98).abs() < f32::EPSILON);
    }

    #[test]
    fn parameter_ids_follow_the_canonical_target_grammar() {
        for value in [
            "layer.body.generator.pulse_width",
            "layer.body.generator.sync_ratio",
            "layer.body.generator.operator.1.ratio",
            "layer.body.generator.operator.4.modulation_amount",
            "layer.body.gain",
            "layer.attack_2.pan",
            "layer.body.tuning",
            "layer.body.processor.tone.cutoff",
            "layer.body.processor.tone.resonance",
            "layer.body.processor.eq.low_q",
            "voice.processor.tone.cutoff",
            "voice.processor.eq.high_q",
            "global.processor.space.mix",
        ] {
            assert!(is_parameter_id(value), "{value} should be valid");
        }
        for value in [
            "",
            "Body",
            "body.part",
            "layer.body",
            "layer.body.gain.extra",
            "layer.Body.gain",
            "layer.body.unknown",
            "layer..gain",
            "layer.body.generator.operator.5.ratio",
            "voice.processor",
            "voice.processor.tone.cutoff.extra",
            "voice.Filter.cutoff",
        ] {
            assert!(!is_parameter_id(value), "{value} should be invalid");
        }
    }

    #[allow(clippy::too_many_lines)]
    fn all_processor_definitions() -> Vec<ProcessorDefinition> {
        use crate::definition::{
            AssetReference, BitcrusherProcessorDefinition, ChorusProcessorDefinition,
            CompressorDetectionMode, CompressorProcessorDefinition, ConvolutionProcessorDefinition,
            DelayFeedbackMode, DelayProcessorDefinition, DelayTimeDefinition, DelayTimeUnit,
            DriveProcessorDefinition, DriveTopologyDefinition, DynamicsDetectorDefinition,
            EnvelopeDetectionMode, EnvelopeTransferProcessorDefinition, EqProcessorDefinition,
            EqSlopeDefinition, FilterModeDefinition, FilterProcessorDefinition,
            FlangerProcessorDefinition, FormantBandDefinition, FormantProcessorDefinition,
            FormantProfileDefinition, FormantTopologyDefinition,
            FrequencyShifterProcessorDefinition, FrequencyShifterStereoMode,
            GateProcessorDefinition, LadderFilterProcessorDefinition, LimiterProcessorDefinition,
            OversamplingModeDefinition, PhaserProcessorDefinition, ProcessorDefinition,
            ResonatorProcessorDefinition, ReverbProcessorDefinition, ReverbTopology,
            SpectralMorphProcessorDefinition, TransientShaperProcessorDefinition,
            VocoderProcessorDefinition,
        };
        vec![
            ProcessorDefinition::Filter(FilterProcessorDefinition {
                id: "filter".to_owned(),
                mode: FilterModeDefinition::LowPass,
                cutoff_hz: 1_000.0,
                resonance: 0.1,
            }),
            ProcessorDefinition::LadderFilter(LadderFilterProcessorDefinition {
                id: "ladder".to_owned(),
                cutoff_hz: 850.0,
                resonance: 0.7,
                drive: 0.3,
                passband_compensation: 0.5,
                oversampling: OversamplingModeDefinition::default(),
            }),
            ProcessorDefinition::Drive(DriveProcessorDefinition {
                id: "drive".to_owned(),
                amount: 0.5,
                mix: 0.5,
                topology: DriveTopologyDefinition::default(),
                oversampling: OversamplingModeDefinition::default(),
                pre_high_pass_hz: 20.0,
                post_low_pass_hz: 18_000.0,
            }),
            ProcessorDefinition::Eq(EqProcessorDefinition {
                id: "eq".to_owned(),
                low_frequency_hz: 200.0,
                low_gain_db: 0.0,
                mid_frequency_hz: 1_000.0,
                mid_gain_db: 0.0,
                mid_q: 1.0,
                high_frequency_hz: 4_000.0,
                high_gain_db: 0.0,
                low_q: 0.707,
                high_q: 0.707,
                high_pass_hz: None,
                high_pass_slope: EqSlopeDefinition::default(),
                low_pass_hz: None,
                low_pass_slope: EqSlopeDefinition::default(),
            }),
            ProcessorDefinition::Formant(FormantProcessorDefinition {
                id: "formant".to_owned(),
                vowel_position: 0.5,
                formant_shift_cents: 0.0,
                throat: 0.5,
                profiles: vec![FormantProfileDefinition {
                    id: "a".to_owned(),
                    formants: vec![FormantBandDefinition {
                        frequency_hz: 800.0,
                        bandwidth_hz: 80.0,
                        gain_db: 0.0,
                    }],
                }],
                mix: 1.0,
                topology: FormantTopologyDefinition::default(),
            }),
            ProcessorDefinition::Resonator(ResonatorProcessorDefinition {
                id: "resonator".to_owned(),
                frequency_hz: 440.0,
                decay_seconds: 1.0,
                damping: 0.5,
                mix: 0.5,
            }),
            ProcessorDefinition::Bitcrusher(BitcrusherProcessorDefinition {
                id: "bitcrusher".to_owned(),
                bit_depth: 8.0,
                sample_rate_ratio: 0.5,
                mix: 1.0,
                dither: true,
                post_filter_hz: None,
            }),
            ProcessorDefinition::Chorus(ChorusProcessorDefinition {
                id: "chorus".to_owned(),
                delay_ms: 15.0,
                rate_hz: 0.5,
                depth: 0.5,
                feedback: 0.2,
                width: 0.8,
                mix: 0.5,
            }),
            ProcessorDefinition::Flanger(FlangerProcessorDefinition {
                id: "flanger".to_owned(),
                delay_ms: 2.0,
                rate_hz: 0.2,
                depth: 0.5,
                feedback: 0.1,
                width: 0.5,
                through_zero: false,
                mix: 0.5,
            }),
            ProcessorDefinition::Phaser(PhaserProcessorDefinition {
                id: "phaser".to_owned(),
                stages: 4,
                center_hz: 1_000.0,
                sweep_octaves: 1.0,
                rate_hz: 0.5,
                depth: 0.5,
                feedback: 0.2,
                width: 0.5,
                mix: 0.5,
            }),
            ProcessorDefinition::FrequencyShifter(FrequencyShifterProcessorDefinition {
                id: "frequency_shifter".to_owned(),
                shift_hz: 100.0,
                stereo_mode: FrequencyShifterStereoMode::default(),
                mix: 0.5,
            }),
            ProcessorDefinition::Delay(DelayProcessorDefinition {
                id: "delay".to_owned(),
                time: DelayTimeDefinition {
                    value: 0.25,
                    unit: DelayTimeUnit::Seconds,
                },
                feedback_mode: DelayFeedbackMode::Stereo,
                feedback: 0.3,
                taps: Vec::new(),
                low_pass_hz: 12_000.0,
                high_pass_hz: 80.0,
                drive: 0.0,
                modulation: 0.0,
                mix: 0.25,
            }),
            ProcessorDefinition::Reverb(ReverbProcessorDefinition {
                id: "reverb".to_owned(),
                topology: ReverbTopology::default(),
                pre_delay_seconds: 0.02,
                decay: 0.5,
                damping: 0.2,
                width: 1.0,
                low_cut_hz: 100.0,
                early_reflections_mix: 0.25,
                mix: 0.5,
            }),
            ProcessorDefinition::Convolution(ConvolutionProcessorDefinition {
                id: "convolution".to_owned(),
                ir: AssetReference {
                    path: "ir.wav".to_owned(),
                    sha256: None,
                },
                gain_db: 0.0,
                mix: 0.5,
            }),
            ProcessorDefinition::Gate(GateProcessorDefinition {
                id: "gate".to_owned(),
                threshold_db: -40.0,
                hysteresis_db: 3.0,
                attack_ms: 2.0,
                hold_ms: 40.0,
                release_ms: 120.0,
                range_db: -24.0,
                detector: DynamicsDetectorDefinition::SelfSignal,
                lookahead_ms: 2.0,
            }),
            ProcessorDefinition::Vocoder(VocoderProcessorDefinition {
                id: "vocoder".to_owned(),
                attack_ms: 10.0,
                release_ms: 100.0,
                modulator_gain_db: 0.0,
                output_gain_db: 0.0,
                unvoiced_mix: 0.25,
                mix: 1.0,
            }),
            ProcessorDefinition::EnvelopeTransfer(EnvelopeTransferProcessorDefinition {
                id: "envelope_transfer".to_owned(),
                attack_ms: 4.0,
                release_ms: 80.0,
                input_gain_db: 0.0,
                floor_db: -48.0,
                mix: 1.0,
                detection_mode: EnvelopeDetectionMode::default(),
                rms_window_ms: 10.0,
                curve: 1.0,
            }),
            ProcessorDefinition::SpectralMorph(SpectralMorphProcessorDefinition {
                id: "spectral_morph".to_owned(),
                morph: 0.5,
                output_gain_db: 0.0,
            }),
            ProcessorDefinition::TransientShaper(TransientShaperProcessorDefinition {
                id: "transient_shaper".to_owned(),
                attack: 0.5,
                sustain: -0.3,
                mix: 1.0,
            }),
            ProcessorDefinition::Compressor(CompressorProcessorDefinition {
                id: "compressor".to_owned(),
                threshold_db: -24.0,
                ratio: 4.0,
                attack_ms: 10.0,
                release_ms: 120.0,
                knee_db: 6.0,
                makeup_gain_db: 0.0,
                mix: 1.0,
                detector: DynamicsDetectorDefinition::SelfSignal,
                detection_mode: CompressorDetectionMode::default(),
                rms_window_ms: 10.0,
                sidechain_hpf_hz: 0.0,
                stereo_link: 1.0,
                auto_release: true,
            }),
            ProcessorDefinition::Limiter(LimiterProcessorDefinition {
                id: "limiter".to_owned(),
                ceiling_db: -1.0,
                release_ms: 80.0,
                input_gain_db: 0.0,
                lookahead_ms: 2.5,
                true_peak: true,
                hold_ms: 2.0,
            }),
        ]
    }

    fn processor_variant_name(processor: &ProcessorDefinition) -> &'static str {
        match processor {
            ProcessorDefinition::Filter(_) => "filter",
            ProcessorDefinition::LadderFilter(_) => "ladder_filter",
            ProcessorDefinition::Drive(_) => "drive",
            ProcessorDefinition::Eq(_) => "eq",
            ProcessorDefinition::Formant(_) => "formant",
            ProcessorDefinition::Resonator(_) => "resonator",
            ProcessorDefinition::Bitcrusher(_) => "bitcrusher",
            ProcessorDefinition::Chorus(_) => "chorus",
            ProcessorDefinition::Flanger(_) => "flanger",
            ProcessorDefinition::Phaser(_) => "phaser",
            ProcessorDefinition::FrequencyShifter(_) => "frequency_shifter",
            ProcessorDefinition::Delay(_) => "delay",
            ProcessorDefinition::Reverb(_) => "reverb",
            ProcessorDefinition::Convolution(_) => "convolution",
            ProcessorDefinition::Gate(_) => "gate",
            ProcessorDefinition::Vocoder(_) => "vocoder",
            ProcessorDefinition::EnvelopeTransfer(_) => "envelope_transfer",
            ProcessorDefinition::SpectralMorph(_) => "spectral_morph",
            ProcessorDefinition::TransientShaper(_) => "transient_shaper",
            ProcessorDefinition::Compressor(_) => "compressor",
            ProcessorDefinition::Limiter(_) => "limiter",
        }
    }

    #[test]
    fn every_processor_catalog_parameter_is_a_valid_target() {
        let mut source = definition();
        source.layers[0].processors = all_processor_definitions();
        let variant_names = source.layers[0]
            .processors
            .iter()
            .map(processor_variant_name)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(variant_names.len(), source.layers[0].processors.len());

        let catalog = ParameterCatalog::from_definition(&source);

        assert_ne!(catalog.parameters(), []);
        for descriptor in catalog.parameters() {
            assert!(
                is_parameter_id(&descriptor.id),
                "{} should be a valid parameter id",
                descriptor.id
            );
        }
    }
}
