/// Cutoff of the global first-order DC blocker at the instrument output.
pub(crate) const OUTPUT_STAGE_CUTOFF_HZ: f64 = 7.0;

pub(crate) fn output_stage_pole(sample_rate: f64) -> f64 {
    (-std::f64::consts::TAU * OUTPUT_STAGE_CUTOFF_HZ / sample_rate).exp()
}

/// Apply the global output-stage DC blocker to a reference signal.
pub(crate) fn output_stage(samples: &[f32], sample_rate: f64) -> Vec<f32> {
    let pole = output_stage_pole(sample_rate);
    let gain = f64::midpoint(1.0, pole);
    let mut previous_input = 0.0;
    let mut previous_output = 0.0;
    samples
        .iter()
        .map(|sample| {
            let input = f64::from(*sample);
            let output = gain * (input - previous_input) + pole * previous_output;
            previous_input = input;
            previous_output = output;
            #[allow(clippy::cast_possible_truncation)]
            {
                output as f32
            }
        })
        .collect()
}
