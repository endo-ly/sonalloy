use super::dsp::StereoDcBlocker;
use super::instrument::GLOBAL_DC_BLOCKER_CUTOFF_HZ;
use crate::compiler::CompiledInstrument;

/// Per-layer stereo signals recorded where layers are mixed into their voice.
///
/// Recording allocates the whole render up front and is enabled only for offline renders.
pub(crate) struct LayerStemCapture {
    layers: Vec<[Vec<f32>; 2]>,
}

impl LayerStemCapture {
    pub(super) fn new(layer_count: usize, frames: usize) -> Self {
        Self {
            layers: (0..layer_count)
                .map(|_| [vec![0.0; frames], vec![0.0; frames]])
                .collect(),
        }
    }

    /// Return the channels of one layer from `start` for `frames` frames.
    pub(super) fn span(
        &mut self,
        layer: usize,
        start: u64,
        frames: usize,
    ) -> Option<[&mut [f32]; 2]> {
        let start = usize::try_from(start).ok()?;
        let range = start..start.checked_add(frames)?;
        let [left, right] = self.layers.get_mut(layer)?;
        Some([left.get_mut(range.clone())?, right.get_mut(range)?])
    }

    /// Apply the instrument's output gain and DC blocker, which are linear and therefore keep the
    /// sum of the layers equal to the mix.
    pub(super) fn finish(mut self, compiled: &CompiledInstrument) -> Vec<[Vec<f32>; 2]> {
        let headroom = compiled.performance.polyphony_headroom_gain;
        for [left, right] in &mut self.layers {
            let mut blocker =
                StereoDcBlocker::new(compiled.process_sample_rate, GLOBAL_DC_BLOCKER_CUTOFF_HZ);
            for (left, right) in left.iter_mut().zip(right) {
                (*left, *right) = blocker.process(*left * headroom, *right * headroom);
            }
        }
        self.layers
    }
}
