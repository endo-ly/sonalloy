use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode, DiagnosticContext};

use crate::render::RenderError;
use sonalloy_runtime::process::ProcessError;

/// Convert a render failure to a frontend diagnostic.
#[must_use]
pub fn from_render_error(error: &RenderError) -> Diagnostic {
    let code = match error {
        RenderError::Process(ProcessError::DspFailure { .. })
        | RenderError::ProcessAt {
            error: ProcessError::DspFailure { .. },
            ..
        } => DiagnosticCode::DspError,
        RenderError::Process(ProcessError::StretchRatioOutOfRange { .. })
        | RenderError::ProcessAt {
            error: ProcessError::StretchRatioOutOfRange { .. },
            ..
        } => DiagnosticCode::InvalidStretchRatio,
        RenderError::Process(_) | RenderError::ProcessAt { .. } => DiagnosticCode::ProcessError,
        RenderError::TraceLimitExceeded { .. } => DiagnosticCode::TraceLimitExceeded,
        _ => DiagnosticCode::RenderError,
    };
    let mut diagnostic = Diagnostic::error(code, error.to_string());
    if let RenderError::ProcessAt {
        block_start_frame, ..
    } = error
    {
        diagnostic.context = Some(Box::new(DiagnosticContext {
            block_start_frame: Some(*block_start_frame),
            ..DiagnosticContext::default()
        }));
    }
    diagnostic
}

#[cfg(test)]
mod tests {
    use super::from_render_error;
    use crate::render::RenderError;
    use sonalloy_runtime::process::ProcessError;
    use sonalloy_schema::diagnostics::DiagnosticCode;

    #[test]
    fn render_stretch_range_errors_use_the_stretch_code() {
        let render = from_render_error(&RenderError::ProcessAt {
            error: ProcessError::StretchRatioOutOfRange { ratio: 2.5 },
            block_start_frame: 12,
        });
        assert_eq!(render.code, DiagnosticCode::InvalidStretchRatio);
        assert_eq!(
            render
                .context
                .as_ref()
                .and_then(|context| context.block_start_frame),
            Some(12)
        );
    }
}
