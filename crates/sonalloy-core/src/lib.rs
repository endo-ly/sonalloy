pub mod analysis;
pub mod asset;
pub mod compiler;
mod correlation;
pub mod diagnostics;
pub mod render;

pub use analysis::{
    ActivityAnalysis, AudioAnalysis, AudioAnalysisError, AudioAnalysisOptions, ContinuityAnalysis,
    LevelAnalysis, SegmentMetrics, SpectralBand, SpectralPeak, SpectrumAnalysis, StereoAnalysis,
    TemporalSegmentAnalysis, analyze_rendered_audio,
};
pub use asset::{
    AudioFileError, AudioFileMetadata, prepare_audio_file, read_audio_file,
    read_audio_file_metadata,
};
pub use compiler::{CompileContext, CompileResult, compile_instrument};
pub use diagnostics::{from_process_error, from_render_error};
pub use render::{
    DEFAULT_TEMPO_BPM, LayerStem, MusicalTimeChange, MusicalTimeMap, OfflineRender,
    OfflineRenderOutput, PreparedMusicalTimeMap, RenderError, RenderObservation, RenderRequest,
    RenderedAudio, render_instrument, render_offline, render_offline_with_reset, render_sine,
    seconds_to_frames,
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
