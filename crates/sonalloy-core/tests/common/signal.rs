/// Root mean square of a sample slice.
pub(crate) fn rms(samples: &[f32]) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let count = samples.len() as f32;
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
}
