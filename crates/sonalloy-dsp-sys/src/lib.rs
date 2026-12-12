mod ffi;
mod modal_resonator;
mod oscillator;
mod stretch;
mod variable_oscillator;

pub use modal_resonator::{DspModalResonator, DspModalResonatorError};
pub use oscillator::{
    DspCapabilities, DspError, DspOscillator, DspOscillatorWaveform, backend_version, capabilities,
};
pub use stretch::{
    DspStretch, DspStretchError, StretchPreset, backend_version as stretch_backend_version,
};
pub use variable_oscillator::DspVariableOscillator;
