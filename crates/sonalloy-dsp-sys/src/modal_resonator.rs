use std::ptr::NonNull;

use thiserror::Error;

use crate::ffi;

/// Errors returned by the native modal resonator boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DspModalResonatorError {
    /// The native object could not be allocated.
    #[error("native object allocation failed")]
    AllocationFailed,
    /// The caller supplied an invalid value.
    #[error("invalid argument")]
    InvalidArgument,
    /// A native handle was null.
    #[error("null native handle")]
    NullHandle,
    /// Processing was requested before preparation.
    #[error("modal resonator is not prepared")]
    NotPrepared,
    /// The native implementation raised an exception.
    #[error("native exception")]
    NativeException,
    /// The native implementation produced a non-finite sample.
    #[error("non-finite output")]
    NonFinite,
    /// The native result code was not recognized.
    #[error("unknown native error code {0}")]
    Unknown(i32),
}

fn result_from_code(code: i32) -> Result<(), DspModalResonatorError> {
    match code {
        ffi::OK => Ok(()),
        ffi::INVALID_ARGUMENT => Err(DspModalResonatorError::InvalidArgument),
        ffi::NULL_HANDLE => Err(DspModalResonatorError::NullHandle),
        ffi::NOT_PREPARED => Err(DspModalResonatorError::NotPrepared),
        ffi::NATIVE_EXCEPTION => Err(DspModalResonatorError::NativeException),
        ffi::NON_FINITE => Err(DspModalResonatorError::NonFinite),
        other => Err(DspModalResonatorError::Unknown(other)),
    }
}

/// Safe owner of one opaque native modal resonator.
pub struct DspModalResonator {
    handle: NonNull<ffi::DspModalResonator>,
    prepared: bool,
}

// SAFETY: The wrapper uniquely owns the native resonator, the native object has no thread
// affinity, and all stateful operations require exclusive `&mut self` access. It is deliberately
// not `Sync`; callers cannot share the mutable native state concurrently.
unsafe impl Send for DspModalResonator {}

impl DspModalResonator {
    /// Create an unprepared modal resonator.
    ///
    /// # Errors
    ///
    /// Returns `DspModalResonatorError::AllocationFailed` when the native object cannot be
    /// allocated.
    pub fn new() -> Result<Self, DspModalResonatorError> {
        let handle = unsafe { ffi::sonalloy_dsp_modal_resonator_create() };
        let handle = NonNull::new(handle).ok_or(DspModalResonatorError::AllocationFailed)?;
        Ok(Self {
            handle,
            prepared: false,
        })
    }

    /// Initialize the resonator for a sample rate and fixed mode count.
    ///
    /// # Errors
    ///
    /// Returns an error when the sample rate, mode count, or native preparation is invalid.
    pub fn prepare(
        &mut self,
        sample_rate: f64,
        mode_count: u8,
    ) -> Result<(), DspModalResonatorError> {
        self.prepared = false;
        let code = unsafe {
            ffi::sonalloy_dsp_modal_resonator_prepare(
                self.handle.as_ptr(),
                sample_rate,
                i32::from(mode_count),
            )
        };
        result_from_code(code)?;
        self.prepared = true;
        Ok(())
    }

    /// Reset the resonator state without reallocating its native object.
    ///
    /// # Errors
    ///
    /// Returns an error before preparation or when the native implementation fails.
    pub fn reset(&mut self) -> Result<(), DspModalResonatorError> {
        let code = unsafe { ffi::sonalloy_dsp_modal_resonator_reset(self.handle.as_ptr()) };
        result_from_code(code)
    }

    /// Process planar input into stereo output while ramping the modal parameters.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid endpoints, mismatched buffers, an unprepared resonator,
    /// or a native failure. The outputs are cleared on failure.
    #[allow(clippy::too_many_arguments)]
    pub fn process_ramp(
        &mut self,
        start_frequency_hz: f32,
        end_frequency_hz: f32,
        start_structure: f32,
        end_structure: f32,
        start_brightness: f32,
        end_brightness: f32,
        start_decay: f32,
        end_decay: f32,
        start_position: f32,
        end_position: f32,
        start_stereo_width: f32,
        end_stereo_width: f32,
        input: &[f32],
        output_left: &mut [f32],
        output_right: &mut [f32],
    ) -> Result<(), DspModalResonatorError> {
        if !self.prepared {
            output_left.fill(0.0);
            output_right.fill(0.0);
            return Err(DspModalResonatorError::NotPrepared);
        }
        let frames = input.len();
        if output_left.len() != frames || output_right.len() != frames {
            output_left.fill(0.0);
            output_right.fill(0.0);
            return Err(DspModalResonatorError::InvalidArgument);
        }
        if input.iter().any(|sample| !sample.is_finite()) {
            output_left.fill(0.0);
            output_right.fill(0.0);
            return Err(DspModalResonatorError::NonFinite);
        }
        let Ok(frames) = u32::try_from(frames) else {
            output_left.fill(0.0);
            output_right.fill(0.0);
            return Err(DspModalResonatorError::InvalidArgument);
        };
        if frames == 0 {
            return Ok(());
        }
        let code = unsafe {
            ffi::sonalloy_dsp_modal_resonator_process_ramp(
                self.handle.as_ptr(),
                input.as_ptr(),
                output_left.as_mut_ptr(),
                output_right.as_mut_ptr(),
                frames,
                start_frequency_hz,
                end_frequency_hz,
                start_structure,
                end_structure,
                start_brightness,
                end_brightness,
                start_decay,
                end_decay,
                start_position,
                end_position,
                start_stereo_width,
                end_stereo_width,
            )
        };
        let result = result_from_code(code);
        if result.is_err() {
            output_left.fill(0.0);
            output_right.fill(0.0);
        }
        result
    }
}

impl Drop for DspModalResonator {
    fn drop(&mut self) {
        unsafe { ffi::sonalloy_dsp_modal_resonator_destroy(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::{DspModalResonator, DspModalResonatorError};
    #[cfg(sonalloy_test_hooks)]
    use crate::ffi;

    #[cfg(sonalloy_test_hooks)]
    unsafe extern "C" {
        fn sonalloy_dsp_test_arm_modal_process_exception(handle: *mut ffi::DspModalResonator);
    }

    fn impulse(frames: usize) -> Vec<f32> {
        let mut input = vec![0.0; frames];
        input[0] = 1.0;
        input
    }

    fn process(resonator: &mut DspModalResonator, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut left = vec![0.0; input.len()];
        let mut right = vec![0.0; input.len()];
        resonator
            .process_ramp(
                440.0, 440.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, input, &mut left,
                &mut right,
            )
            .expect("modal processing");
        (left, right)
    }

    #[test]
    fn lifecycle_and_mode_contract_are_enforced() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        let input = [1.0_f32; 4];
        let mut left = [1.0_f32; 4];
        let mut right = [1.0_f32; 4];
        assert_eq!(
            resonator.process_ramp(
                440.0, 440.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, &input,
                &mut left, &mut right,
            ),
            Err(DspModalResonatorError::NotPrepared)
        );
        assert!(left.iter().all(|sample| *sample == 0.0));
        assert!(right.iter().all(|sample| *sample == 0.0));
        assert_eq!(resonator.prepare(48_000.0, 4), Ok(()));
        assert_eq!(
            resonator.prepare(48_000.0, 6),
            Err(DspModalResonatorError::InvalidArgument)
        );
    }

    #[test]
    fn processing_is_finite_stereo_and_reset_is_bit_exact() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 8)
            .expect("modal resonator preparation");
        let input = impulse(256);
        let (first_left, first_right) = process(&mut resonator, &input);
        assert!(first_left.iter().all(|sample| sample.is_finite()));
        assert!(first_right.iter().all(|sample| sample.is_finite()));
        assert!(
            first_left
                .iter()
                .zip(&first_right)
                .any(|(left, right)| left.to_bits() != right.to_bits())
        );
        resonator.reset().expect("modal reset");
        let (second_left, second_right) = process(&mut resonator, &input);
        assert_eq!(first_left, second_left);
        assert_eq!(first_right, second_right);
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn strike_position_attenuates_the_even_modes() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 8)
            .expect("modal resonator preparation");
        let input = impulse(4_096);
        let mut magnitude_at = |position: f32| {
            let mut left = vec![0.0; input.len()];
            let mut right = vec![0.0; input.len()];
            resonator
                .process_ramp(
                    440.0, 440.0, 0.5, 0.5, 0.6, 0.6, 0.9, 0.9, position, position, 0.0, 0.0,
                    &input, &mut left, &mut right,
                )
                .expect("modal processing");
            resonator.reset().expect("modal reset");
            let frequency = 907.0_f64;
            let mut real = 0.0;
            let mut imaginary = 0.0;
            for (index, sample) in left.iter().enumerate() {
                let phase = std::f64::consts::TAU * frequency * index as f64 / 48_000.0;
                real += f64::from(*sample) * phase.cos();
                imaginary -= f64::from(*sample) * phase.sin();
            }
            real.hypot(imaginary)
        };
        let edge = magnitude_at(0.15);
        let center = magnitude_at(0.5);
        assert!(edge > 0.0);
        assert!(center < edge * 0.25, "center {center}, edge {edge}");
    }

    #[test]
    fn invalid_input_clears_output() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 4)
            .expect("modal resonator preparation");
        let input = [0.0_f32; 4];
        let mut left = [1.0_f32; 4];
        let mut right = [1.0_f32; 4];
        assert_eq!(
            resonator.process_ramp(
                440.0, 24_000.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, &input,
                &mut left, &mut right,
            ),
            Err(DspModalResonatorError::InvalidArgument)
        );
        assert!(left.iter().all(|sample| *sample == 0.0));
        assert!(right.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn stale_non_finite_outputs_are_overwritten_by_processing() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 4)
            .expect("modal resonator preparation");
        let input = impulse(4);
        let mut left = [f32::NAN; 4];
        let mut right = [f32::INFINITY; 4];
        resonator
            .process_ramp(
                440.0, 440.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, &input,
                &mut left, &mut right,
            )
            .expect("non-finite outputs are writable buffers");
        assert!(left.iter().all(|sample| sample.is_finite()));
        assert!(right.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn mismatched_output_lengths_are_rejected() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 4)
            .expect("modal resonator preparation");
        let input = [0.0_f32; 4];
        let mut left = [1.0_f32; 4];
        let mut right = [1.0_f32; 3];
        assert_eq!(
            resonator.process_ramp(
                440.0, 440.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, &input,
                &mut left, &mut right,
            ),
            Err(DspModalResonatorError::InvalidArgument)
        );
        assert!(left.iter().all(|sample| *sample == 0.0));
        assert!(right.iter().all(|sample| *sample == 0.0));
    }

    #[cfg(sonalloy_test_hooks)]
    #[test]
    fn native_exception_clears_output() {
        let mut resonator = DspModalResonator::new().expect("modal resonator allocation");
        resonator
            .prepare(48_000.0, 4)
            .expect("modal resonator preparation");
        unsafe { sonalloy_dsp_test_arm_modal_process_exception(resonator.handle.as_ptr()) };
        let input = [0.0_f32; 4];
        let mut left = [1.0_f32; 4];
        let mut right = [1.0_f32; 4];
        assert_eq!(
            resonator.process_ramp(
                440.0, 440.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.15, 0.15, 0.6, 0.6, &input,
                &mut left, &mut right,
            ),
            Err(DspModalResonatorError::NativeException)
        );
        assert!(left.iter().all(|sample| *sample == 0.0));
        assert!(right.iter().all(|sample| *sample == 0.0));
    }
}
