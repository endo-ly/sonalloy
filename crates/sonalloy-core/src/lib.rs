pub mod analysis;
pub mod asset;
pub mod compiler;
mod correlation;
pub mod definition;
pub mod diagnostics;
pub mod parameter;
pub mod process;
pub mod render;
pub mod runtime;
pub mod trace;

pub use analysis::{
    ActivityAnalysis, AudioAnalysis, AudioAnalysisError, AudioAnalysisOptions, ContinuityAnalysis,
    LevelAnalysis, SegmentMetrics, SpectralBand, SpectralPeak, SpectrumAnalysis, StereoAnalysis,
    TemporalSegmentAnalysis, analyze_rendered_audio,
};
pub use asset::{
    AudioFileError, AudioFileMetadata, PreparedAudio, PreparedAudioChannels, PreparedAudioSource,
    SampleMetadata, prepare_audio_file, read_audio_file, read_audio_file_metadata,
};
pub use compiler::{
    CompileContext, CompileResult, CompiledAdditive, CompiledAdditiveParameters,
    CompiledAdditivePartial, CompiledBitcrusherParameters, CompiledBitcrusherProcessor,
    CompiledChokeGroups, CompiledChorusProcessor, CompiledCompressorDetectionMode,
    CompiledCompressorParameters, CompiledCompressorProcessor, CompiledConvolutionParameters,
    CompiledConvolutionProcessor, CompiledDelayTap, CompiledDelayTime, CompiledDynamicsDetector,
    CompiledEnvelopeDetectionMode, CompiledEnvelopeTransferParameters,
    CompiledEnvelopeTransferProcessor, CompiledEqParameters, CompiledEqProcessor,
    CompiledExternalAudioInput, CompiledFlangerProcessor, CompiledFormant, CompiledFormantBand,
    CompiledFormantParameters, CompiledFormantProcessor, CompiledFormantProcessorParameters,
    CompiledFormantProfile, CompiledFrequencyShifterParameters, CompiledFrequencyShifterProcessor,
    CompiledGateParameters, CompiledGateProcessor, CompiledGranular, CompiledGranularParameters,
    CompiledInstrument, CompiledInstrumentSource, CompiledInstrumentSourceKind, CompiledLfo,
    CompiledLimiterParameters, CompiledLimiterProcessor, CompiledModal, CompiledModalParameters,
    CompiledModulationDelayParameters, CompiledMseg, CompiledMsegSegment, CompiledOperator,
    CompiledOperatorModulation, CompiledOperatorParameters, CompiledOperatorTopology,
    CompiledPerformance, CompiledPerformanceMode, CompiledPhaserParameters,
    CompiledPhaserProcessor, CompiledPhysicalExciter, CompiledPhysicalString,
    CompiledPhysicalStringParameters, CompiledResonatorParameters, CompiledResonatorProcessor,
    CompiledReverbProcessor, CompiledReverbTopology, CompiledSampleDirection, CompiledSampleHold,
    CompiledSampleLoop, CompiledSamplePlayback, CompiledSampleTime, CompiledSmoothRandom,
    CompiledSource, CompiledSourceRef, CompiledSpectral, CompiledSpectralMorphParameters,
    CompiledSpectralMorphProcessor, CompiledSpectralParameters, CompiledStep,
    CompiledStretchLatency, CompiledTptHpf, CompiledTransientShaperParameters,
    CompiledTransientShaperProcessor, CompiledVector, CompiledVocoderParameters,
    CompiledVocoderProcessor, CompiledVoiceSource, CompiledVoiceStealing, CompiledWaveSequence,
    CompiledWaveSequenceDuration, CompiledWaveSequenceStep, CompiledWaveSequenceStepPlayback,
    CompiledWavetable, CompiledWavetableParameters, GeneratorOutputMode, InstrumentSourceHandle,
    PreparedSpectralAsset, PreparedWavetable, PreparedWavetableBand, PreparedWavetableFrame,
    ReverbEarlyTap, SPECTRAL_MORPH_FFT_SIZE, SPECTRAL_MORPH_HOP_SIZE,
    SPECTRAL_MORPH_LATENCY_FRAMES, SourceHandle, VOCODER_BANDS, WavetableSourceMetadata,
    compile_instrument,
};
pub use definition::{
    AdditiveDefinition, AdditivePartialDefinition, AdsrCurve, AdsrDefinition,
    AnalogDriftDefinition, AssetReference, BitcrusherProcessorDefinition, CURRENT_SCHEMA_VERSION,
    ChokeGroupDefinition, ChorusProcessorDefinition, CompressorDetectionMode,
    CompressorProcessorDefinition, ConvolutionProcessorDefinition, DEFAULT_DECLICK_FLOOR_SECONDS,
    DelayFeedbackMode, DelayProcessorDefinition, DelayTapDefinition, DelayTimeDefinition,
    DelayTimeUnit, DriveProcessorDefinition, DriveTopologyDefinition, DynamicsDetectorDefinition,
    EnvelopeDetectionMode, EnvelopeFollowerDefinition, EnvelopeTransferProcessorDefinition,
    EqProcessorDefinition, EqSlopeDefinition, ExternalAudioChannels, ExternalAudioInputDefinition,
    FilterModeDefinition, FilterProcessorDefinition, FlangerProcessorDefinition,
    FormantBandDefinition, FormantDefinition, FormantProcessorDefinition, FormantProfileDefinition,
    FormantTopologyDefinition, FrequencyShifterProcessorDefinition, FrequencyShifterStereoMode,
    GateProcessorDefinition, GeneratorDefinition, GranularDefinition, GranularWindow,
    HardSyncDefinition, InstrumentDefinition, InstrumentMetadata, InstrumentRecommendedRange,
    LadderFilterProcessorDefinition, LayerDefinition, LayerTriggerDefinition, LayerTriggerEvent,
    LimiterProcessorDefinition, ModalDefinition, ModulationDepthControl, ModulationDepthDefinition,
    ModulationDurationDefinition, ModulationDurationUnit, ModulationRateDefinition,
    ModulationRateUnit, ModulationSegmentCurve, MonoChannelMode, MsegDefinition,
    MsegLoopDefinition, MsegSegmentDefinition, NoiseColor, NoiseDefinition,
    NonlinearScopeDefinition, OperatorAlgorithm, OperatorDefinition, OperatorModulationDefinition,
    OperatorModulationMode, OscillatorDefinition, OscillatorFeedbackDefinition, OscillatorWaveform,
    OversamplingModeDefinition, PerformanceDefinition, PhaseDistortionDefinition, PhaseMode,
    PhaserProcessorDefinition, PhysicalExciterDefinition, PhysicalStringDefinition,
    PolyphonyHeadroomMode, PortamentoDefinition, ProcessorDefinition, ResonatorProcessorDefinition,
    ReverbProcessorDefinition, ReverbTopology, SampleDefinition, SampleInterpolation,
    SampleLoopDefinition, SampleNormalizationDefinition, SampleNormalizationMeasure,
    SampleNormalizationScope, SampleNoteOffBehavior, SamplePlaybackDirection,
    SampleRegionDefinition, SampleStretchOptions, SampleStretchPreset, SampleTimeDefinition,
    SampleZoneDefinition, SampleZonePlaybackDefinition, SpectralDefinition,
    SpectralMorphProcessorDefinition, TransientShaperProcessorDefinition, UnisonDefinition,
    UnisonDetuneCurve, VocoderProcessorDefinition, VoiceStealingDefinition, WaveSequenceDefinition,
    WaveSequenceDirection, WaveSequenceDurationDefinition, WaveSequenceStepDefinition,
    WaveSequenceStepPlayback, WavefoldDefinition, WaveshapingDefinition, WavetableDefinition,
    WavetableFramePhaseMode,
};
pub use definition::{
    LfoDefinition, LfoPhaseMode, LfoWaveform, MacroDefinition, ModEnvelopeDefinition,
    ModulationCurve, ModulationDefinition, ModulationRouteDefinition, ModulationSourceDefinition,
    RandomDefinition, SampleHoldDefinition, SmoothRandomDefinition, StepModulatorDefinition,
    VectorDefinition,
};
pub use diagnostics::{
    Diagnostic, DiagnosticCode, DiagnosticContext, DiagnosticSeverity, from_render_error,
};
pub use parameter::{
    BUILTIN_SOURCE_IDS, ModulationUnit, ParameterCatalog, ParameterCatalogRevision,
    ParameterDescriptor, ParameterHandle, ParameterOwner, ParameterScale, ParameterUnit,
    ParameterValueError, VectorAxis, global_processor_parameter_id, is_component_id,
    is_parameter_id, layer_generator_parameter_id, layer_parameter_id,
    layer_processor_parameter_id, voice_processor_parameter_id,
};
pub use process::{
    DEFAULT_TIME_SIGNATURE, DspFailureKind, InstrumentProcessor, NoteId, ProcessBlock,
    ProcessContext, ProcessError, ProcessEvent, ProcessEventKind, ProcessSpec,
    ProcessorFailureKind, ScheduledEvent, TimeSignature, TransportState,
};
pub use render::{
    DEFAULT_TEMPO_BPM, MusicalTimeChange, MusicalTimeMap, PreparedMusicalTimeMap, RenderError,
    RenderRequest, RenderedAudio, render_instrument, render_instrument_with_input,
    render_instrument_with_input_and_reset, render_instrument_with_input_and_trace,
    render_instrument_with_musical_time_map, render_instrument_with_reset,
    render_instrument_with_tempo, render_instrument_with_trace, render_sine, seconds_to_frames,
};
pub use runtime::{
    GenerationId, InstrumentRuntime, MAX_LIVE_GENERATIONS, PrepareUpdateError,
    PreparedInstrumentUpdate, PublishError, PublishOutcome, ReactivationReason,
    ReclaimableRuntimeResource, ReclaimableRuntimeResourceKind, RuntimeState, SineRuntime,
    VoiceState,
};
pub use trace::{
    MAX_TRACE_OBSERVATIONS, RenderTraceReport, TraceContribution, TraceDepth, TraceObservation,
    TraceParameterReport, TraceRequest, TraceRoute, TraceVoice, TraceVoiceState,
};

/// Backend metadata exposed without backend-specific types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo {
    /// Human-readable backend version.
    pub version: String,
}

/// Return backend metadata for diagnostics and render reports.
#[must_use]
pub fn backend_info() -> BackendInfo {
    BackendInfo {
        version: sonalloy_dsp_sys::backend_version(),
    }
}

#[cfg(test)]
mod test_allocator {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCATION_COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    struct CountingAllocator;

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc(layout) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc_zeroed(layout) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) };
        }

        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let pointer = unsafe { System.realloc(pointer, layout, new_size) };
            if !pointer.is_null() {
                record_allocation();
            }
            pointer
        }
    }

    fn record_allocation() {
        ALLOCATION_COUNT.with(|count| {
            if let Some(value) = count.get() {
                count.set(Some(value.saturating_add(1)));
            }
        });
    }

    pub(crate) fn count_allocations(function: impl FnOnce()) -> usize {
        let previous = ALLOCATION_COUNT.with(|count| count.replace(Some(0)));
        assert!(
            previous.is_none(),
            "allocation measurement cannot be nested"
        );
        function();
        ALLOCATION_COUNT.with(|count| {
            count
                .replace(None)
                .expect("allocation measurement was unexpectedly disabled")
        })
    }
}
