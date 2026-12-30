//! Compiled runtime IR and pure preparation helpers shared by the compiler and runtime.

pub mod convolution;
pub mod generator;
pub mod modulation;
pub mod processor;
pub mod spectral;

pub use convolution::*;
pub use generator::*;
pub use modulation::*;
pub use processor::*;
pub use spectral::{PreparedSpectralAsset, SpectralSynthesisPlan};

use std::num::NonZeroU8;

use sonalloy_schema::definition::{
    ChokeGroupDefinition, ExternalAudioChannels, LayerTriggerEvent, MacroDefinition,
    VectorDefinition,
};
use sonalloy_schema::diagnostics::Diagnostic;
use sonalloy_schema::parameter::{
    ParameterCatalog, ParameterCatalogRevision, ParameterDescriptor, ParameterHandle,
};

pub const BASIC_FREQUENCY_LIMIT_RATIO: f64 = 0.45;
pub const PHYSICAL_FREQUENCY_LIMIT_RATIO: f64 = BASIC_FREQUENCY_LIMIT_RATIO;

/// Return the maximum frequency accepted for a sample rate and ratio.
#[must_use]
pub fn effective_max_frequency(sample_rate: f64, ratio: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    {
        (sample_rate * ratio) as f32
    }
}
/// Number of fixed bands in the vocoder.
pub const VOCODER_BANDS: usize = 24;
/// FFT size used by the spectral morph processor.
pub const SPECTRAL_MORPH_FFT_SIZE: usize = 1024;
/// Hop size used by the spectral morph processor.
pub const SPECTRAL_MORPH_HOP_SIZE: usize = 256;
/// Fixed latency of the spectral morph processor in frames.
pub const SPECTRAL_MORPH_LATENCY_FRAMES: usize = 1024;

/// Runtime-independent instrument configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledInstrument {
    /// Sample rate used to compile sample and time-dependent values.
    pub process_sample_rate: f64,
    /// Maximum latency used to align layer paths before voice mixing.
    pub layer_alignment_latency_frames: usize,
    /// Fixed latency from instrument input events to final output.
    pub reported_latency_frames: usize,
    /// External audio bus requirement, when present.
    pub external_audio: Option<CompiledExternalAudioInput>,
    /// Metadata copied from the Definition.
    pub metadata: CompiledMetadata,
    /// Compiled performance settings.
    pub performance: CompiledPerformance,
    /// Optional per-voice analog pitch and filter drift.
    pub analog_drift: Option<CompiledAnalogDrift>,
    /// Enabled layers in Definition order.
    pub layers: Box<[CompiledLayer]>,
    /// Processors applied after the layer mix for each voice.
    pub voice_processors: Box<[CompiledProcessor]>,
    /// Processors applied after the voice sum for the instrument.
    pub global_processors: Box<[CompiledProcessor]>,
    /// Dense continuous parameter catalog.
    pub parameter_catalog: ParameterCatalog,
    /// Product-level maximum values after processor-specific runtime limits.
    pub effective_parameter_maxima: Box<[f32]>,
    /// Voice-scoped source table.
    pub sources: Box<[CompiledSource]>,
    /// Voice sources referenced by at least one compiled route.
    pub used_voice_sources: Box<[bool]>,
    /// Instrument-scoped source table.
    pub instrument_sources: Box<[CompiledInstrumentSource]>,
    /// Compiled vector bindings.
    pub vectors: Box<[CompiledVector]>,
    /// Macro definitions retained for inspection metadata.
    pub macro_definitions: Box<[MacroDefinition]>,
    /// Vector definitions retained for inspection metadata.
    pub vector_definitions: Box<[VectorDefinition]>,
    /// Compiled routes grouped by target handle.
    pub routes: Box<[CompiledRoute]>,
    /// Route range for each parameter handle.
    pub route_ranges: Box<[RouteRange]>,
    /// Warnings retained for inspection and review output.
    pub diagnostics: Box<[Diagnostic]>,
}

impl CompiledInstrument {
    /// Return parameter descriptors in stable Definition order.
    #[must_use]
    pub fn parameters(&self) -> &[ParameterDescriptor] {
        self.parameter_catalog.parameters()
    }

    /// Return the latency used to align layer paths before voice mixing.
    #[must_use]
    pub fn layer_alignment_latency_frames(&self) -> usize {
        self.layer_alignment_latency_frames
    }

    /// Return the fixed latency from instrument input events to output.
    #[must_use]
    pub fn reported_latency_frames(&self) -> usize {
        self.reported_latency_frames
    }

    /// Return the deterministic revision of the parameter catalog.
    #[must_use]
    pub fn parameter_catalog_revision(&self) -> ParameterCatalogRevision {
        self.parameter_catalog.revision()
    }

    /// Resolve a canonical parameter identifier for control code.
    #[must_use]
    pub fn parameter_handle(&self, id: &str) -> Option<ParameterHandle> {
        self.parameter_catalog.parameter_handle(id)
    }

    /// Return one descriptor by handle.
    #[must_use]
    pub fn parameter_descriptor(&self, handle: ParameterHandle) -> Option<&ParameterDescriptor> {
        self.parameter_catalog.descriptor(handle)
    }

    /// Return the effective maximum for one parameter handle.
    #[must_use]
    pub(crate) fn effective_parameter_maximum(&self, handle: ParameterHandle) -> Option<f32> {
        self.effective_parameter_maxima.get(handle.index()).copied()
    }

    /// Return the route slice for one target handle.
    #[must_use]
    pub fn routes_for(&self, handle: ParameterHandle) -> &[CompiledRoute] {
        self.routes_for_checked(handle).unwrap_or(&[])
    }

    /// Return the route slice for one target handle when present.
    #[must_use]
    pub(crate) fn routes_for_checked(&self, handle: ParameterHandle) -> Option<&[CompiledRoute]> {
        let range = self.route_ranges.get(handle.index())?;
        let end = range.start.checked_add(range.len)?;
        self.routes.get(range.start..end)
    }

    /// Return the number of external input channels required by this instrument.
    #[must_use]
    pub fn required_input_channels(&self) -> usize {
        self.external_audio
            .map_or(0, |input| input.channels.channel_count())
    }
}

/// Compiled external input channel requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledExternalAudioInput {
    /// Required input layout.
    pub channels: ExternalAudioChannels,
}

/// Compiled metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledMetadata {
    /// Instrument name.
    pub name: String,
    /// Optional author.
    pub author: Option<String>,
    /// Optional description.
    pub description: Option<String>,
}

/// Compiled performance settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledPerformance {
    /// Performance mode and transition policy.
    pub mode: CompiledPerformanceMode,
    /// Number of prepared voices.
    pub voice_count: usize,
    /// Gain applied to the summed voices before the global processors.
    pub polyphony_headroom_gain: f32,
}

/// Compiled deterministic analog drift settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompiledAnalogDrift {
    /// Peak pitch drift in cents.
    pub pitch_cents: f32,
    /// Peak filter drift in cents.
    pub filter_cents: f32,
    /// Drift node rate in hertz.
    pub rate_hz: f32,
    /// Deterministic drift seed.
    pub seed: u64,
}

/// Compiled performance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledPerformanceMode {
    /// Polyphonic voice allocation.
    Polyphonic {
        /// Voice stealing policy.
        voice_stealing: CompiledVoiceStealing,
        /// Choke group assignment of every MIDI key.
        choke_groups: CompiledChokeGroups,
    },
    /// Last-note-priority monophonic performance.
    Monophonic {
        /// Whether connected notes retain voice state.
        legato: bool,
        /// Glide duration in frames.
        portamento_frames: Option<usize>,
    },
}

/// Choke group index assigned to each MIDI key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledChokeGroups {
    group_by_key: [Option<NonZeroU8>; 128],
}

impl CompiledChokeGroups {
    /// Build the key-to-group table for the compiled instrument.
    #[must_use]
    pub fn new(groups: &[ChokeGroupDefinition]) -> Self {
        let mut group_by_key = [None; 128];
        for (index, group) in groups.iter().enumerate() {
            let tag = u8::try_from(index + 1).ok().and_then(NonZeroU8::new);
            for key in &group.keys {
                if let Some(slot) = group_by_key.get_mut(usize::from(*key)) {
                    *slot = tag;
                }
            }
        }
        Self { group_by_key }
    }

    /// Return the zero-based choke group index of a MIDI key.
    #[must_use]
    pub fn group_of(&self, key: u8) -> Option<u8> {
        self.group_by_key
            .get(usize::from(key))
            .copied()
            .flatten()
            .map(|tag| tag.get() - 1)
    }
}

/// Compiled voice allocation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledVoiceStealing {
    /// Prefer quiet releasing voices, then oldest active voices.
    QuietestReleasingThenOldest,
}

/// Parameter handles used by one compiled layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledLayerParameters {
    /// Layer gain handle.
    pub gain: ParameterHandle,
    /// Layer pan handle.
    pub pan: ParameterHandle,
    /// Layer tuning handle.
    pub tuning: ParameterHandle,
}

/// Compiled layer configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledLayer {
    /// Original index in the Definition layer array.
    pub definition_index: usize,
    /// Stable layer identifier.
    pub id: String,
    /// Compiled trigger conditions.
    pub trigger: CompiledLayerTrigger,
    /// Dense choke group identity resolved during compilation.
    pub choke_group: Option<usize>,
    /// Runtime parameter bindings.
    pub parameters: CompiledLayerParameters,
    /// Sample-rate-specific envelope.
    pub envelope: CompiledAdsr,
    /// Compiled generator.
    pub generator: CompiledGenerator,
    /// Maximum latency along the layer's generator and processor path.
    pub max_path_latency_frames: usize,
    /// Processors applied after the generator.
    pub processors: Box<[CompiledProcessor]>,
}

/// Compiled trigger conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledLayerTrigger {
    /// Event at which the layer starts.
    pub event: LayerTriggerEvent,
    /// Lowest accepted MIDI note.
    pub key_min: u8,
    /// Highest accepted MIDI note.
    pub key_max: u8,
    /// Lowest accepted velocity.
    pub velocity_min: u8,
    /// Highest accepted velocity.
    pub velocity_max: u8,
}

impl CompiledLayerTrigger {
    pub(crate) fn matches(self, note_number: u8, velocity: u8) -> bool {
        (self.key_min..=self.key_max).contains(&note_number)
            && (self.velocity_min..=self.velocity_max).contains(&velocity)
    }
}

/// Compute the stable FNV-1a hash of a modulation source identifier.
#[must_use]
pub fn source_id_hash(source_id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in source_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Convert cents to a frequency ratio.
#[must_use]
pub(crate) fn cents_to_ratio(cents: f32) -> f32 {
    2.0_f32.powf(cents / 1200.0)
}

/// Convert a MIDI note and tuning ratio to frequency in Hz.
#[must_use]
pub(crate) fn midi_note_frequency(note_number: u8, tuning_ratio: f32) -> f32 {
    440.0 * 2.0_f32.powf((f32::from(note_number) - 69.0) / 12.0) * tuning_ratio
}
