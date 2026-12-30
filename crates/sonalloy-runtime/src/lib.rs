use std::sync::Arc;

pub mod audio;
pub mod ir;
pub mod process;
pub mod trace;

use crate::ir::CompiledInstrument;

pub(crate) mod adsr;
pub mod dsp;
pub(crate) mod external_audio;
pub(crate) mod formant;
pub(crate) mod fractional_delay;
pub(crate) mod generator;
mod instrument;
pub(crate) mod interpolation;
pub(crate) mod mix;
pub(crate) mod modulation;
pub use modulation::route_domain_delta;
pub(crate) mod processor;
mod random;
pub(crate) mod sample;
pub(crate) mod sine;
pub(crate) mod smoothing;
pub(crate) mod source;
mod stem;
mod voice;
pub(crate) use instrument::TracedVoice;
pub use instrument::{
    GenerationId, InstrumentRuntime, MAX_LIVE_GENERATIONS, PrepareUpdateError,
    PreparedInstrumentUpdate, PublishError, PublishOutcome, ReactivationReason,
    ReclaimableRuntimeResource, ReclaimableRuntimeResourceKind, RuntimeState,
};
pub use sine::SineRuntime;
pub use voice::VoiceState;

/// Internal runtime APIs exposed only for integration tests in dependent crates.
#[cfg(feature = "internal-tests")]
#[doc(hidden)]
pub mod test_internal {
    pub use crate::external_audio::ExternalAudioBlock;
    pub use crate::instrument::{QUANTUM_FRAMES, RuntimeGeneration, SUB_QUANTUM_FRAMES};
    pub use crate::modulation::ValueSpan;
    pub use crate::processor::{LimiterRuntime, ProcessorTargetSpan, ReverbRuntime};
    pub use crate::smoothing::{ExponentialSmoother, ParameterSmoother};
    pub use crate::voice::{PreparedLayerSelection, VoiceRuntime, VoiceState};
}

impl CompiledInstrument {
    /// Create a fresh runtime instance that owns no active audio state yet.
    #[must_use]
    pub fn instantiate(self: &Arc<Self>) -> InstrumentRuntime {
        InstrumentRuntime::new(Arc::clone(self))
    }
}

/// Return the bytes allocated by Spectral Morph's runtime-owned buffers.
///
/// The result includes the fixed FFT, history, overlap-add, window, and scratch buffers, plus the
/// stereo external-input alignment delay requested by `alignment_frames`.
#[must_use]
pub fn spectral_morph_runtime_buffer_bytes(alignment_frames: usize) -> usize {
    processor::spectral_morph_runtime_buffer_bytes(alignment_frames)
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
