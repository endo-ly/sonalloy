use sonalloy_dsp_sys::{
    DspError, DspOscillator, DspOscillatorWaveform, DspVariableOscillator, capabilities,
};

fn render_blocks(block_size: usize, waveform: DspOscillatorWaveform) -> Vec<f32> {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, waveform)
        .expect("oscillator preparation");

    let mut output = Vec::with_capacity(48_000);
    let mut block = vec![0.0_f32; block_size];
    while output.len() < 48_000 {
        let frames = (48_000 - output.len()).min(block_size);
        oscillator
            .process(440.0, &mut block[..frames])
            .expect("oscillator process");
        output.extend_from_slice(&block[..frames]);
    }
    output
}

fn positive_zero_crossings(samples: &[f32]) -> usize {
    samples
        .windows(2)
        .filter(|window| window[0] <= 0.0 && window[1] > 0.0)
        .count()
}

#[test]
fn lifecycle_and_reset_are_safe() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    let mut output = [1.0_f32; 64];

    assert_eq!(
        oscillator.process(440.0, &mut output),
        Err(DspError::NotPrepared)
    );
    assert!(output.iter().all(|sample| sample.abs() < f32::EPSILON));
    for sample_rate in [0.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            oscillator.prepare(sample_rate, DspOscillatorWaveform::Sine),
            Err(DspError::InvalidArgument)
        );
    }
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    oscillator
        .process(440.0, &mut output)
        .expect("oscillator process");
    assert!(output.iter().all(|sample| sample.is_finite()));
    assert!(output.iter().any(|sample| sample.abs() > 0.5));
    assert!(output.iter().all(|sample| sample.abs() <= 1.1));

    oscillator.reset().expect("oscillator reset");
    let mut after_reset = [0.0_f32; 64];
    oscillator
        .process(440.0, &mut after_reset)
        .expect("oscillator process after reset");
    for (before, after) in output.iter().zip(after_reset.iter()) {
        assert!((before - after).abs() < 1.0e-7);
    }
}

#[test]
fn failed_prepare_invalidates_previous_preparation() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");

    let mut output = [1.0_f32; 2];
    oscillator
        .process(440.0, &mut output)
        .expect("initial oscillator process");

    assert_eq!(
        oscillator.prepare(0.0, DspOscillatorWaveform::Sine),
        Err(DspError::InvalidArgument)
    );
    output.fill(1.0);
    assert_eq!(
        oscillator.process(440.0, &mut output),
        Err(DspError::NotPrepared)
    );
    assert!(output.iter().all(|sample| sample.abs() < f32::EPSILON));

    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator re-preparation");
    assert!(oscillator.process(440.0, &mut output).is_ok());
}

#[test]
fn block_sizes_produce_the_same_signal() {
    let reference = render_blocks(64, DspOscillatorWaveform::Sine);
    for block_size in [257, 1024] {
        let candidate = render_blocks(block_size, DspOscillatorWaveform::Sine);
        assert_eq!(candidate.len(), reference.len());
        for (left, right) in reference.iter().zip(candidate.iter()) {
            assert!((left - right).abs() < 1.0e-6);
        }
    }
}

#[test]
fn waveform_generation_is_finite_and_the_signal_keeps_its_frequency() {
    let sine = render_blocks(257, DspOscillatorWaveform::Sine);
    let crossings = positive_zero_crossings(&sine);
    let crossing_count = u32::try_from(crossings).expect("crossing count fits in u32");
    let frame_count = u32::try_from(sine.len()).expect("frame count fits in u32");
    let estimated_frequency = f64::from(crossing_count) * 48_000.0 / f64::from(frame_count);
    assert!((estimated_frequency - 440.0).abs() < 1.0);

    for waveform in [
        DspOscillatorWaveform::Sine,
        DspOscillatorWaveform::Saw,
        DspOscillatorWaveform::Triangle,
        DspOscillatorWaveform::Square,
        DspOscillatorWaveform::Pulse,
    ] {
        let mut oscillator = DspOscillator::new().expect("oscillator allocation");
        oscillator
            .prepare(48_000.0, waveform)
            .expect("oscillator preparation");
        let mut output = [0.0_f32; 4_096];
        if waveform == DspOscillatorWaveform::Pulse {
            oscillator
                .process_with_pulse_width(440.0, 0.5, &mut output)
                .expect("pulse process");
        } else {
            oscillator
                .process(440.0, &mut output)
                .expect("waveform process");
        }
        assert!(
            output.iter().all(|sample| sample.is_finite()),
            "{waveform:?} generated a non-finite sample"
        );
        assert!(
            output.iter().any(|sample| sample.abs() > 0.1),
            "{waveform:?} generated silence"
        );
        let peak = output.iter().map(|sample| sample.abs()).fold(0.0, f32::max);
        assert!(peak <= 2.0, "{waveform:?} peak was {peak}");
    }
}

#[test]
fn pulse_width_changes_the_native_waveform() {
    let mut narrow = DspOscillator::new().expect("narrow oscillator allocation");
    let mut wide = DspOscillator::new().expect("wide oscillator allocation");
    narrow
        .prepare(48_000.0, DspOscillatorWaveform::Pulse)
        .expect("narrow oscillator preparation");
    wide.prepare(48_000.0, DspOscillatorWaveform::Pulse)
        .expect("wide oscillator preparation");
    let mut narrow_output = [0.0_f32; 4_096];
    let mut wide_output = [0.0_f32; 4_096];
    narrow
        .process_with_pulse_width(220.0, 0.25, &mut narrow_output)
        .expect("narrow pulse process");
    wide.process_with_pulse_width(220.0, 0.75, &mut wide_output)
        .expect("wide pulse process");
    let difference = narrow_output
        .iter()
        .zip(wide_output)
        .map(|(narrow, wide)| f64::from((*narrow - wide).abs()))
        .sum::<f64>();
    assert!(difference > 10.0);
}

#[test]
fn arbitrary_phase_reset_is_reproducible() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let mut initial = [0.0_f32; 64];
    oscillator
        .process(440.0, &mut initial)
        .expect("initial process");
    oscillator.reset_phase(0.25).expect("phase reset");
    let mut shifted = [0.0_f32; 64];
    oscillator
        .process(440.0, &mut shifted)
        .expect("shifted process");
    assert!(
        initial
            .iter()
            .zip(shifted)
            .any(|(initial, shifted)| (initial - shifted).abs() > 0.01)
    );

    oscillator.reset_phase(0.25).expect("repeat phase reset");
    let mut repeated = [0.0_f32; 64];
    oscillator
        .process(440.0, &mut repeated)
        .expect("repeated shifted process");
    assert_eq!(
        shifted
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>(),
        repeated
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        oscillator.reset_phase(f32::NAN),
        Err(DspError::InvalidArgument)
    );
}

#[test]
fn triangle_reset_clears_integrator_state() {
    let mut reused = DspOscillator::new().expect("reused oscillator allocation");
    let mut fresh = DspOscillator::new().expect("fresh oscillator allocation");
    reused
        .prepare(48_000.0, DspOscillatorWaveform::Triangle)
        .expect("reused oscillator preparation");
    fresh
        .prepare(48_000.0, DspOscillatorWaveform::Triangle)
        .expect("fresh oscillator preparation");

    let mut warmup = [0.0_f32; 512];
    reused
        .process(440.0, &mut warmup)
        .expect("triangle warmup process");
    reused.reset_phase(0.25).expect("triangle phase reset");
    fresh.reset_phase(0.25).expect("fresh triangle phase reset");

    let mut reused_output = [0.0_f32; 128];
    let mut fresh_output = [0.0_f32; 128];
    reused
        .process(440.0, &mut reused_output)
        .expect("reused triangle process after reset");
    fresh
        .process(440.0, &mut fresh_output)
        .expect("fresh triangle process");
    assert_eq!(
        reused_output
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>(),
        fresh_output
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>()
    );
}

#[test]
fn pulse_width_ramp_is_stable_when_partitioned() {
    let mut whole = DspOscillator::new().expect("whole oscillator allocation");
    let mut split = DspOscillator::new().expect("split oscillator allocation");
    whole
        .prepare(48_000.0, DspOscillatorWaveform::Pulse)
        .expect("whole oscillator preparation");
    split
        .prepare(48_000.0, DspOscillatorWaveform::Pulse)
        .expect("split oscillator preparation");
    whole.reset_phase(0.0).expect("whole reset");
    split.reset_phase(0.0).expect("split reset");
    let mut whole_output = [0.0_f32; 128];
    whole
        .process_ramp_with_pulse_width(220.0, 880.0, 0.25, 0.75, &mut whole_output)
        .expect("whole pulse ramp");
    let mut split_output = [0.0_f32; 128];
    split
        .process_ramp_with_pulse_width(220.0, 440.0, 0.25, 0.5, &mut split_output[..64])
        .expect("first pulse ramp");
    split
        .process_ramp_with_pulse_width(440.0, 880.0, 0.5, 0.75, &mut split_output[64..])
        .expect("second pulse ramp");
    let maximum_difference = whole_output
        .iter()
        .zip(split_output)
        .map(|(whole, split)| (whole - split).abs())
        .fold(0.0, f32::max);
    assert!(
        maximum_difference <= 5.0e-5,
        "partitioned pulse ramp differed by {maximum_difference}"
    );
}

#[test]
fn pulse_width_errors_clear_the_output() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Pulse)
        .expect("oscillator preparation");
    let mut output = [1.0_f32; 8];
    assert_eq!(
        oscillator.process_with_pulse_width(440.0, -0.1, &mut output),
        Err(DspError::InvalidArgument)
    );
    assert!(output.iter().all(|sample| sample.abs() < f32::EPSILON));
    output.fill(1.0);
    assert_eq!(
        oscillator.process_ramp_with_pulse_width(440.0, 880.0, 0.5, 1.1, &mut output),
        Err(DspError::InvalidArgument)
    );
    assert!(output.iter().all(|sample| sample.abs() < f32::EPSILON));
}

#[test]
fn empty_buffer_and_native_guard_are_safe() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let mut empty = [];
    oscillator
        .process(440.0, &mut empty)
        .expect("empty buffer process");

    let mut buffer = [0.0_f32; 66];
    buffer[0] = 122.0;
    buffer[65] = 123.0;
    oscillator
        .process(440.0, &mut buffer[1..65])
        .expect("guarded buffer process");
    assert!((buffer[0] - 122.0).abs() < f32::EPSILON);
    assert!((buffer[65] - 123.0).abs() < f32::EPSILON);
}

#[test]
fn oscillator_frequency_ramp_is_finite_and_preserves_guards() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let mut output = [0.0_f32; 66];
    output[0] = 7.0;
    output[65] = 8.0;
    oscillator
        .process_ramp(220.0, 880.0, &mut output[1..65])
        .expect("oscillator frequency ramp");
    assert!((output[0] - 7.0).abs() < f32::EPSILON);
    assert!((output[65] - 8.0).abs() < f32::EPSILON);
    assert!(output[1..65].iter().all(|sample| sample.is_finite()));
    assert!(output[1..65].iter().any(|sample| sample.abs() > 0.1));
}

#[test]
fn oscillator_frequency_ramp_rejects_invalid_input_and_clears_output() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let mut output = [1.0_f32; 8];
    assert_eq!(
        oscillator.process_ramp(220.0, f32::NAN, &mut output),
        Err(DspError::InvalidArgument)
    );
    assert!(output.iter().all(|sample| sample.abs() < f32::EPSILON));
}

#[test]
fn copy_state_requires_matching_preparation() {
    let mut sine = DspOscillator::new().expect("oscillator allocation");
    sine.prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("sine preparation");
    let mut saw = DspOscillator::new().expect("oscillator allocation");
    saw.prepare(48_000.0, DspOscillatorWaveform::Saw)
        .expect("saw preparation");
    assert_eq!(saw.copy_state(&sine), Err(DspError::InvalidArgument));

    let mut other_rate = DspOscillator::new().expect("oscillator allocation");
    other_rate
        .prepare(44_100.0, DspOscillatorWaveform::Sine)
        .expect("other rate preparation");
    assert_eq!(sine.copy_state(&other_rate), Err(DspError::InvalidArgument));

    let mut variable = DspVariableOscillator::new().expect("oscillator allocation");
    variable
        .prepare(48_000.0, DspOscillatorWaveform::Saw)
        .expect("variable saw preparation");
    let mut variable_other_rate = DspVariableOscillator::new().expect("oscillator allocation");
    variable_other_rate
        .prepare(44_100.0, DspOscillatorWaveform::Saw)
        .expect("variable other rate preparation");
    assert_eq!(
        variable.copy_state(&variable_other_rate),
        Err(DspError::InvalidArgument)
    );
}

#[test]
fn variable_oscillator_copy_state_copies_waveshape() {
    let mut source = DspVariableOscillator::new().expect("oscillator allocation");
    source
        .prepare(48_000.0, DspOscillatorWaveform::Triangle)
        .expect("triangle preparation");
    let mut destination = DspVariableOscillator::new().expect("oscillator allocation");
    destination
        .prepare(48_000.0, DspOscillatorWaveform::Saw)
        .expect("saw preparation");

    let mut warmup = [0.0_f32; 64];
    source
        .process(220.0, 660.0, 0.4, &mut warmup)
        .expect("source warmup");
    destination.copy_state(&source).expect("compatible copy");

    let mut source_output = [0.0_f32; 128];
    let mut destination_output = [0.0_f32; 128];
    source
        .process(220.0, 660.0, 0.5, &mut source_output)
        .expect("source process");
    destination
        .process(220.0, 660.0, 0.5, &mut destination_output)
        .expect("destination process");
    assert_eq!(
        source_output
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>(),
        destination_output
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>()
    );
}

#[test]
fn variable_oscillator_extreme_frequencies_and_pulse_widths_stay_finite() {
    for waveform in [
        DspOscillatorWaveform::Saw,
        DspOscillatorWaveform::Triangle,
        DspOscillatorWaveform::Square,
        DspOscillatorWaveform::Pulse,
    ] {
        let mut oscillator = DspVariableOscillator::new().expect("oscillator allocation");
        oscillator
            .prepare(48_000.0, waveform)
            .expect("hard sync preparation");
        let mut output = [0.0_f32; 256];
        for pulse_width in [0.0, 1.0] {
            oscillator
                .process(
                    f32::from_bits(1),
                    f32::from_bits(1),
                    pulse_width,
                    &mut output,
                )
                .expect("extreme frequency process");
            assert!(
                output.iter().all(|sample| sample.is_finite()),
                "{waveform:?} with pulse width {pulse_width} generated a non-finite sample"
            );
        }
        oscillator
            .process_ramp(220.0, 220.0, 660.0, 660.0, 0.0, 1.0, &mut output)
            .expect("fast pulse width ramp");
        assert!(
            output.iter().all(|sample| sample.is_finite()),
            "{waveform:?} fast pulse width ramp generated a non-finite sample"
        );
    }
}

#[test]
fn backend_reports_capabilities() {
    assert_eq!(
        capabilities(),
        sonalloy_dsp_sys::DspCapabilities {
            sine: true,
            saw: true,
            triangle: true,
            square: true,
            pulse: true,
        }
    );
}

#[test]
fn triangle_reset_at_arbitrary_phase_has_no_transient() {
    for phase in [0.13_f32, 0.37, 0.71] {
        let mut oscillator = DspOscillator::new().expect("oscillator allocation");
        oscillator
            .prepare(48_000.0, DspOscillatorWaveform::Triangle)
            .expect("triangle preparation");
        oscillator.reset_phase(phase).expect("triangle phase reset");
        let mut output = [0.0_f32; 480];
        oscillator
            .process(100.0, &mut output)
            .expect("triangle process");
        assert!(output.iter().all(|sample| sample.is_finite()));
        let maximum = output
            .iter()
            .fold(0.0_f32, |value, sample| value.max(sample.abs()));
        #[allow(clippy::cast_precision_loss)]
        let mean = output.iter().sum::<f32>() / output.len() as f32;
        assert!(maximum > 0.9 && maximum < 1.1, "phase {phase}: {maximum}");
        assert!(mean.abs() < 0.01, "phase {phase}: {mean}");
    }
}

#[test]
fn hard_sync_initial_phase_is_applied_and_deterministic() {
    let mut oscillator = sonalloy_dsp_sys::DspVariableOscillator::new().expect("oscillator");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Saw)
        .expect("hard sync preparation");

    oscillator.reset_phase(0.25).expect("initial phase");
    let mut first = [0.0_f32; 256];
    oscillator
        .process(220.0, 660.0, 0.5, &mut first)
        .expect("hard sync process");
    oscillator.reset_phase(0.25).expect("repeated phase");
    let mut repeated = [0.0_f32; 256];
    oscillator
        .process(220.0, 660.0, 0.5, &mut repeated)
        .expect("hard sync repeat");
    assert!(
        first
            .iter()
            .zip(&repeated)
            .all(|(left, right)| left.to_bits() == right.to_bits())
    );

    oscillator.reset_phase(0.75).expect("shifted phase");
    let mut shifted = [0.0_f32; 256];
    oscillator
        .process(220.0, 660.0, 0.5, &mut shifted)
        .expect("hard sync shifted");
    assert!(
        first
            .iter()
            .zip(&shifted)
            .any(|(left, right)| (left - right).abs() > 0.01)
    );
    assert_eq!(oscillator.reset_phase(1.5), Err(DspError::InvalidArgument));
}

#[test]
fn frequency_ramp_tracks_the_double_precision_geometric_curve() {
    let mut oscillator = DspOscillator::new().expect("oscillator allocation");
    oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let mut ramped = [0.0_f32; 4_096];
    oscillator
        .process_ramp(1_000.0, 2_000.0, &mut ramped)
        .expect("frequency ramp");

    let mut reference_oscillator = DspOscillator::new().expect("oscillator allocation");
    reference_oscillator
        .prepare(48_000.0, DspOscillatorWaveform::Sine)
        .expect("oscillator preparation");
    let log_ratio = (2_000.0_f64 / 1_000.0).ln();
    let mut reference = [0.0_f32; 4_096];
    let reference_frames = reference.len();
    for (index, sample) in reference.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let position = index as f64 / reference_frames as f64;
        #[allow(clippy::cast_possible_truncation)]
        let frequency = (1_000.0 * (log_ratio * position).exp()) as f32;
        reference_oscillator
            .process(frequency, std::slice::from_mut(sample))
            .expect("reference process");
    }
    let difference = ramped
        .iter()
        .zip(&reference)
        .map(|(left, right)| (left - right).abs())
        .fold(0.0_f32, f32::max);
    assert!(difference < 1.0e-4, "ramp difference {difference}");
}
