/// Pearson zero-mean correlation over finite sample pairs in `0..len`.
///
/// `pair` returns the left and right sample at one index. Pairs where either sample is
/// non-finite are skipped. The result is clamped to `[-1.0, 1.0]`.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn zero_mean_correlation(len: usize, pair: impl Fn(usize) -> (f32, f32)) -> Option<f32> {
    let mut count = 0_usize;
    let mut left_sum = 0.0_f64;
    let mut right_sum = 0.0_f64;
    for index in 0..len {
        let (left, right) = pair(index);
        if left.is_finite() && right.is_finite() {
            left_sum += f64::from(left);
            right_sum += f64::from(right);
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let (left_mean, right_mean) = (left_sum / count as f64, right_sum / count as f64);
    let (mut numerator, mut left_energy, mut right_energy) = (0.0_f64, 0.0_f64, 0.0_f64);
    for index in 0..len {
        let (left, right) = pair(index);
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        let left_delta = f64::from(left) - left_mean;
        let right_delta = f64::from(right) - right_mean;
        numerator += left_delta * right_delta;
        left_energy += left_delta * left_delta;
        right_energy += right_delta * right_delta;
    }
    let denominator = (left_energy * right_energy).sqrt();
    (denominator > 0.0).then(|| ((numerator / denominator) as f32).clamp(-1.0, 1.0))
}
