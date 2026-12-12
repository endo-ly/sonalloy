use std::os::raw::{c_char, c_double, c_float, c_int, c_uint};

#[repr(C)]
pub(crate) struct DspOscillator {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct DspVariableOscillator {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct DspModalResonator {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct DspStretch {
    _private: [u8; 0],
}

pub(crate) const OK: c_int = 0;
pub(crate) const INVALID_ARGUMENT: c_int = 1;
pub(crate) const NULL_HANDLE: c_int = 2;
pub(crate) const NOT_PREPARED: c_int = 3;
pub(crate) const UNSUPPORTED_WAVEFORM: c_int = 4;
pub(crate) const NATIVE_EXCEPTION: c_int = 5;
pub(crate) const NON_FINITE: c_int = 6;
pub(crate) const WAVEFORM_SINE: c_int = 0;
pub(crate) const WAVEFORM_SAW: c_int = 1;
pub(crate) const WAVEFORM_TRIANGLE: c_int = 2;
pub(crate) const WAVEFORM_SQUARE: c_int = 3;
pub(crate) const WAVEFORM_PULSE: c_int = 4;
pub(crate) const CAPABILITY_SINE: c_uint = 1 << 0;
pub(crate) const CAPABILITY_SAW: c_uint = 1 << 1;
pub(crate) const CAPABILITY_TRIANGLE: c_uint = 1 << 2;
pub(crate) const CAPABILITY_SQUARE: c_uint = 1 << 3;
pub(crate) const CAPABILITY_PULSE: c_uint = 1 << 4;
pub(crate) const STRETCH_OK: c_int = 0;
pub(crate) const STRETCH_INVALID_ARGUMENT: c_int = 1;
pub(crate) const STRETCH_NULL_HANDLE: c_int = 2;
pub(crate) const STRETCH_NOT_PREPARED: c_int = 3;
pub(crate) const STRETCH_NATIVE_EXCEPTION: c_int = 5;
pub(crate) const STRETCH_NON_FINITE: c_int = 6;

unsafe extern "C" {
    pub(crate) fn sonalloy_dsp_backend_version() -> *const c_char;
    pub(crate) fn sonalloy_dsp_capabilities() -> c_uint;
    pub(crate) fn sonalloy_dsp_oscillator_create() -> *mut DspOscillator;
    pub(crate) fn sonalloy_dsp_oscillator_destroy(handle: *mut DspOscillator);
    pub(crate) fn sonalloy_dsp_oscillator_prepare(
        handle: *mut DspOscillator,
        sample_rate: c_double,
        waveform: c_int,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_reset(handle: *mut DspOscillator) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_reset_phase(
        handle: *mut DspOscillator,
        phase: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_copy_state(
        destination: *mut DspOscillator,
        source: *const DspOscillator,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_process(
        handle: *mut DspOscillator,
        frequency_hz: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_process_with_pulse_width(
        handle: *mut DspOscillator,
        frequency_hz: c_float,
        pulse_width: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_process_ramp(
        handle: *mut DspOscillator,
        start_frequency_hz: c_float,
        end_frequency_hz: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_oscillator_process_ramp_with_pulse_width(
        handle: *mut DspOscillator,
        start_frequency_hz: c_float,
        end_frequency_hz: c_float,
        start_pulse_width: c_float,
        end_pulse_width: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;

    pub(crate) fn sonalloy_dsp_variable_oscillator_create() -> *mut DspVariableOscillator;
    pub(crate) fn sonalloy_dsp_variable_oscillator_destroy(handle: *mut DspVariableOscillator);
    pub(crate) fn sonalloy_dsp_variable_oscillator_prepare(
        handle: *mut DspVariableOscillator,
        sample_rate: c_double,
        waveform: c_int,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_variable_oscillator_reset(
        handle: *mut DspVariableOscillator,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_variable_oscillator_reset_phase(
        handle: *mut DspVariableOscillator,
        phase: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_variable_oscillator_copy_state(
        destination: *mut DspVariableOscillator,
        source: *const DspVariableOscillator,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_variable_oscillator_process(
        handle: *mut DspVariableOscillator,
        master_frequency_hz: c_float,
        slave_frequency_hz: c_float,
        pulse_width: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_variable_oscillator_process_ramp(
        handle: *mut DspVariableOscillator,
        start_master_frequency_hz: c_float,
        end_master_frequency_hz: c_float,
        start_slave_frequency_hz: c_float,
        end_slave_frequency_hz: c_float,
        start_pulse_width: c_float,
        end_pulse_width: c_float,
        output: *mut c_float,
        frames: c_uint,
    ) -> c_int;

    pub(crate) fn sonalloy_dsp_modal_resonator_create() -> *mut DspModalResonator;
    pub(crate) fn sonalloy_dsp_modal_resonator_destroy(handle: *mut DspModalResonator);
    pub(crate) fn sonalloy_dsp_modal_resonator_prepare(
        handle: *mut DspModalResonator,
        sample_rate: c_double,
        mode_count: c_int,
    ) -> c_int;
    pub(crate) fn sonalloy_dsp_modal_resonator_reset(handle: *mut DspModalResonator) -> c_int;
    pub(crate) fn sonalloy_dsp_modal_resonator_process_ramp(
        handle: *mut DspModalResonator,
        input: *const c_float,
        output_left: *mut c_float,
        output_right: *mut c_float,
        frames: c_uint,
        frequency_start: c_float,
        frequency_end: c_float,
        structure_start: c_float,
        structure_end: c_float,
        brightness_start: c_float,
        brightness_end: c_float,
        decay_start: c_float,
        decay_end: c_float,
        position_start: c_float,
        position_end: c_float,
        stereo_width_start: c_float,
        stereo_width_end: c_float,
    ) -> c_int;

    pub(crate) fn sonalloy_stretch_backend_version() -> *const c_char;
    pub(crate) fn sonalloy_stretch_create() -> *mut DspStretch;
    pub(crate) fn sonalloy_stretch_destroy(handle: *mut DspStretch);
    pub(crate) fn sonalloy_stretch_prepare(
        handle: *mut DspStretch,
        channels: c_int,
        sample_rate: c_double,
        preset: c_int,
        max_input_frames: c_uint,
        max_output_frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_reset(handle: *mut DspStretch) -> c_int;
    pub(crate) fn sonalloy_stretch_set_transpose_factor(
        handle: *mut DspStretch,
        multiplier: c_float,
        tonality_limit_hz: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_set_formant_semitones(
        handle: *mut DspStretch,
        semitones: c_float,
        compensate_pitch: bool,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_set_formant_base(
        handle: *mut DspStretch,
        base_freq_hz: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_output_seek_length(
        handle: *const DspStretch,
        playback_rate: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_output_seek(
        handle: *mut DspStretch,
        input_buffers: *const *const c_float,
        input_frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_process(
        handle: *mut DspStretch,
        input_buffers: *const *const c_float,
        input_frames: c_uint,
        output_buffers: *mut *mut c_float,
        output_frames: c_uint,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_flush(
        handle: *mut DspStretch,
        output_buffers: *mut *mut c_float,
        output_frames: c_uint,
        playback_rate: c_float,
    ) -> c_int;
    pub(crate) fn sonalloy_stretch_input_latency(handle: *const DspStretch) -> c_int;
    pub(crate) fn sonalloy_stretch_output_latency(handle: *const DspStretch) -> c_int;
    pub(crate) fn sonalloy_stretch_interval_samples(handle: *const DspStretch) -> c_int;

}
