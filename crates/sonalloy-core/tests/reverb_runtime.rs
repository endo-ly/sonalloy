mod allocator {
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

mod support {
    use sonalloy_schema::definition::{
        AdsrDefinition, CURRENT_SCHEMA_VERSION, GeneratorDefinition, InstrumentDefinition,
        InstrumentMetadata, LayerDefinition, LayerTriggerDefinition, LayerTriggerEvent,
        OscillatorDefinition, OscillatorWaveform, PerformanceDefinition, VoiceStealingDefinition,
    };

    pub(crate) fn definition() -> InstrumentDefinition {
        InstrumentDefinition {
            schema_version: CURRENT_SCHEMA_VERSION,
            external_audio: None,
            metadata: InstrumentMetadata {
                name: "Test".to_owned(),
                author: None,
                description: None,
                category: None,
                tags: Vec::new(),
                recommended_range: None,
            },
            performance: PerformanceDefinition::Polyphonic {
                polyphony: 4,
                voice_stealing: VoiceStealingDefinition::QuietestReleasingThenOldest,
                choke_groups: Vec::new(),
                headroom: sonalloy_schema::definition::PolyphonyHeadroomMode::Auto,
            },
            layers: vec![LayerDefinition {
                id: "body".to_owned(),
                enabled: true,
                trigger: LayerTriggerDefinition {
                    event: LayerTriggerEvent::NoteOn,
                    key_min: 0,
                    key_max: 127,
                    velocity_min: 1,
                    velocity_max: 127,
                },
                gain_db: -12.0,
                choke_group: None,
                pan: 0.0,
                tuning_cents: 0.0,
                envelope: AdsrDefinition {
                    attack_seconds: 0.01,
                    decay_seconds: 0.2,
                    sustain_level: 0.7,
                    release_seconds: 0.3,
                    attack_curve: sonalloy_schema::definition::AdsrCurve::Logarithmic,
                    decay_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                    release_curve: sonalloy_schema::definition::AdsrCurve::Exponential,
                    decay_depth_db: 60.0,
                    declick: true,
                },
                generator: GeneratorDefinition::Oscillator(OscillatorDefinition {
                    waveform: OscillatorWaveform::Sine,
                    phase_mode: sonalloy_schema::definition::PhaseMode::Reset,
                    phase: 0.0,
                    hard_sync: None,
                    waveshaping: None,
                    phase_distortion: None,
                    wavefold: None,
                    feedback: None,
                    unison: None,
                    nonlinear_scope: sonalloy_schema::definition::NonlinearScopeDefinition::default(
                    ),
                }),
                processors: Vec::new(),
            }],
            voice_processors: Vec::new(),
            global_processors: Vec::new(),
            modulation: None,
            macros: Vec::new(),
            vectors: Vec::new(),
            analog_drift: None,
        }
    }
}

mod reverb_tests {
    use std::path::PathBuf;

    use crate::support::definition;
    use sonalloy_core::compiler::{CompileContext, compile_instrument};
    use sonalloy_runtime::ir::{CompiledProcessorKind, CompiledReverbProcessor};
    use sonalloy_runtime::process::ProcessSpec;
    use sonalloy_runtime::test_internal::ReverbRuntime;
    use sonalloy_runtime::test_internal::ValueSpan;
    use sonalloy_schema::definition::{
        ProcessorDefinition, ReverbProcessorDefinition, ReverbTopology,
    };

    fn context() -> CompileContext {
        CompileContext {
            definition_base_dir: std::path::PathBuf::from("."),
            process_spec: ProcessSpec::new(48_000.0, 257, 0, 2).expect("valid process spec"),
        }
    }

    fn compiled(
        topology: ReverbTopology,
        sample_rate: f64,
        low_cut_hz: f32,
    ) -> CompiledReverbProcessor {
        let mut source = definition();
        source
            .global_processors
            .push(ProcessorDefinition::Reverb(ReverbProcessorDefinition {
                id: "space".to_owned(),
                topology,
                pre_delay_seconds: 0.0,
                decay: 0.8,
                damping: 0.3,
                width: 1.0,
                low_cut_hz,
                early_reflections_mix: 0.25,
                mix: 1.0,
            }));
        let mut context = context();
        context.process_spec =
            ProcessSpec::new(sample_rate, 257, 0, 2).expect("valid process spec");
        context.definition_base_dir = PathBuf::from(".");
        let compiled = compile_instrument(&source, &context)
            .instrument
            .expect("reverb compiles");
        let CompiledProcessorKind::Reverb(reverb) = &compiled.global_processors[0].processor else {
            panic!("global processor is a reverb");
        };
        reverb.clone()
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn render(
        runtime: &mut ReverbRuntime,
        left: &mut [f32],
        right: &mut [f32],
        decay: f32,
        damping: f32,
        mix: f32,
    ) {
        runtime
            .process(
                span(decay),
                span(damping),
                span(1.0),
                span(mix),
                left,
                right,
            )
            .expect("reverb processes");
    }

    fn render_chunked(
        runtime: &mut ReverbRuntime,
        left: &mut [f32],
        right: &mut [f32],
        chunk: usize,
    ) {
        for (left, right) in left.chunks_mut(chunk).zip(right.chunks_mut(chunk)) {
            render(runtime, left, right, 0.8, 0.3, 0.7);
        }
    }

    fn energy(left: &[f32], right: &[f32], range: std::ops::Range<usize>) -> f64 {
        left[range.clone()]
            .iter()
            .chain(&right[range])
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum()
    }

    #[test]
    fn both_topologies_keep_the_excited_side_louder_during_early_reflections() {
        for topology in [ReverbTopology::Plate, ReverbTopology::Hall] {
            let mut runtime = ReverbRuntime::new(&compiled(topology, 48_000.0, 100.0));
            let mut left = vec![0.0; 4_096];
            let mut right = vec![0.0; 4_096];
            left[0] = 1.0;
            render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);

            let left_energy = energy(&left, &right, 0..576);
            let right_energy = energy(&right, &right, 0..576);
            assert!(
                left_energy > right_energy * 1.2,
                "{topology:?} left={left_energy} right={right_energy}"
            );
        }
    }

    #[test]
    fn damping_keeps_the_high_frequency_decay_ratio_rate_independent() {
        let mut levels = Vec::new();
        for sample_rate in [48_000.0, 96_000.0] {
            let mut runtime =
                ReverbRuntime::new(&compiled(ReverbTopology::Plate, sample_rate, 100.0));
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let frames = (sample_rate * 0.4) as usize;
            let mut left = vec![0.0; frames];
            let mut right = vec![0.0; frames];
            left[0] = 1.0;
            render(&mut runtime, &mut left, &mut right, 0.8, 0.8, 1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let early = (sample_rate * 0.10) as usize..(sample_rate * 0.20) as usize;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let late = (sample_rate * 0.30) as usize..(sample_rate * 0.40) as usize;
            let early_energy = energy(&left, &right, early);
            let late_energy = energy(&left, &right, late);
            levels.push(10.0 * (late_energy / early_energy).log10());
        }
        assert!(
            (levels[0] - levels[1]).abs() < 1.5,
            "decay ratios {levels:?}"
        );
    }

    #[test]
    fn wet_low_cut_attenuates_a_forty_hertz_tone() {
        let mut levels = Vec::new();
        for low_cut_hz in [20.0, 100.0] {
            let mut runtime =
                ReverbRuntime::new(&compiled(ReverbTopology::Plate, 48_000.0, low_cut_hz));
            let mut left = vec![0.0; 96_000];
            let mut right = vec![0.0; 96_000];
            for (index, sample) in left[..48_000].iter_mut().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f32::consts::TAU * 40.0 * index as f32 / 48_000.0;
                *sample = phase.sin();
            }
            right[..48_000].copy_from_slice(&left[..48_000]);
            render(&mut runtime, &mut left, &mut right, 0.9, 0.3, 1.0);
            let tail = energy(&left, &right, 48_000..96_000);
            levels.push(tail);
        }
        assert!(levels[1] < levels[0] * 0.6, "low cut levels {levels:?}");
    }

    #[test]
    fn output_is_independent_of_process_chunking() {
        let compiled = compiled(ReverbTopology::Plate, 48_000.0, 100.0);
        let mut whole = ReverbRuntime::new(&compiled);
        let mut whole_left = vec![0.0; 2_048];
        let mut whole_right = vec![0.0; 2_048];
        whole_left[0] = 1.0;
        whole_right[3] = -0.5;
        render(&mut whole, &mut whole_left, &mut whole_right, 0.8, 0.3, 0.7);

        for chunk in [1, 17, 32, 256] {
            let mut split = ReverbRuntime::new(&compiled);
            let mut split_left = vec![0.0; 2_048];
            let mut split_right = vec![0.0; 2_048];
            split_left[0] = 1.0;
            split_right[3] = -0.5;
            render_chunked(&mut split, &mut split_left, &mut split_right, chunk);
            let mut maximum = (0.0_f32, 0_usize);
            for (index, (whole, split)) in whole_left
                .iter()
                .zip(&split_left)
                .chain(whole_right.iter().zip(&split_right))
                .enumerate()
            {
                let difference = (whole - split).abs();
                if difference > maximum.0 {
                    maximum = (difference, index);
                }
            }
            assert!(maximum.0 < 1.0e-6, "chunk {chunk} differs: {maximum:?}");
        }
    }

    #[test]
    fn reset_reproduces_the_same_output() {
        let compiled = compiled(ReverbTopology::Hall, 48_000.0, 100.0);
        let mut runtime = ReverbRuntime::new(&compiled);
        let mut first_left = vec![0.0; 1_024];
        let mut first_right = vec![0.0; 1_024];
        first_left[0] = 1.0;
        render(
            &mut runtime,
            &mut first_left,
            &mut first_right,
            0.8,
            0.3,
            1.0,
        );
        runtime.reset();
        let mut second_left = vec![0.0; 1_024];
        let mut second_right = vec![0.0; 1_024];
        second_left[0] = 1.0;
        render(
            &mut runtime,
            &mut second_left,
            &mut second_right,
            0.8,
            0.3,
            1.0,
        );
        assert_eq!(first_left, second_left);
        assert_eq!(first_right, second_right);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let mut runtime = ReverbRuntime::new(&compiled(ReverbTopology::Plate, 48_000.0, 100.0));
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);
        let allocations = crate::allocator::count_allocations(|| {
            render(&mut runtime, &mut left, &mut right, 0.8, 0.3, 1.0);
        });
        assert_eq!(allocations, 0);
    }
}
