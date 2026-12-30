mod limiter_true_peak {
    use sonalloy_core::{AudioAnalysisOptions, RenderedAudio, analyze_rendered_audio};
    use sonalloy_runtime::dsp::TRUE_PEAK_GROUP_DELAY_FRAMES;
    use sonalloy_runtime::ir::{CompiledLimiterParameters, CompiledLimiterProcessor};
    use sonalloy_runtime::test_internal::{LimiterRuntime, ValueSpan};
    use sonalloy_schema::parameter::ParameterHandle;

    const SAMPLE_RATE: u32 = 48_000;
    const LOOKAHEAD_FRAMES: usize = 120;

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn compiled(true_peak: bool, hold_ms: f32) -> CompiledLimiterProcessor {
        let hold_frames = (hold_ms * SAMPLE_RATE as f32 / 1_000.0).round() as usize;
        CompiledLimiterProcessor {
            lookahead_frames: LOOKAHEAD_FRAMES,
            true_peak,
            latency_frames: LOOKAHEAD_FRAMES
                + if true_peak {
                    TRUE_PEAK_GROUP_DELAY_FRAMES
                } else {
                    0
                },
            hold_frames,
            release_fast_coeff: 0.999,
            release_slow_coeff: 0.999_9,
            program_coeff: 0.999_9,
            parameters: CompiledLimiterParameters {
                ceiling_db: ParameterHandle::new(0),
                input_gain_db: ParameterHandle::new(1),
            },
        }
    }

    fn process(runtime: &mut LimiterRuntime, left: &mut [f32], right: &mut [f32], ceiling_db: f32) {
        runtime
            .process(span(ceiling_db), span(0.0), left, right)
            .expect("limiter processes");
    }

    fn max_db_over_ceiling(ceiling_db: f32, channels: &[Vec<f32>; 2]) -> f32 {
        let audio = RenderedAudio {
            sample_rate: SAMPLE_RATE,
            channels: channels.to_vec(),
        };
        let analysis = analyze_rendered_audio(&audio, AudioAnalysisOptions::default())
            .expect("limited audio analyses");
        analysis
            .level
            .true_peak_dbtp
            .expect("limited tone has a true peak")
            - ceiling_db
    }

    fn sine(
        frames: usize,
        frequency: f64,
        amplitude: f32,
        sample_rate: f64,
        phase_offset: f64,
    ) -> Vec<f32> {
        (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * frequency * index as f64 / sample_rate;
                #[allow(clippy::cast_possible_truncation)]
                {
                    amplitude * (phase + phase_offset).sin() as f32
                }
            })
            .collect()
    }

    #[test]
    fn true_peak_detection_limits_inter_sample_overshoot() {
        let ceiling_db = -3.0_f32;
        let tone = sine(
            4_096,
            f64::from(SAMPLE_RATE) / 4.0,
            1.0,
            f64::from(SAMPLE_RATE),
            std::f64::consts::FRAC_PI_4,
        );
        let sample_peak = tone
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!((sample_peak - std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-5);
        let mut left = tone.clone();
        let mut right = tone;

        let mut runtime = LimiterRuntime::new(&compiled(true, 2.0));
        process(&mut runtime, &mut left, &mut right, ceiling_db);

        let overshoot = max_db_over_ceiling(ceiling_db, &[left, right]);
        assert!(
            overshoot <= 0.05,
            "true peak exceeded the ceiling by {overshoot} dB"
        );
    }
}
