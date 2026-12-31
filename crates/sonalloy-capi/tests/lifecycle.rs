use std::ptr;
use std::sync::{Arc, Barrier, mpsc};
use std::thread;

use sonalloy_capi::{
    SonalloyCompiledInstrument, SonalloyEvent, SonalloyProcessContext, SonalloyProcessSpec,
    SonalloyPublishOutcome, SonalloyResult, SonalloyStringView, sonalloy_compile_json,
    sonalloy_compiled_destroy, sonalloy_reclaimable_destroy, sonalloy_runtime_activate,
    sonalloy_runtime_create, sonalloy_runtime_deactivate, sonalloy_runtime_destroy,
    sonalloy_runtime_process, sonalloy_runtime_publish, sonalloy_runtime_reset,
    sonalloy_runtime_state, sonalloy_runtime_take_reclaimable, sonalloy_update_destroy,
    sonalloy_update_prepare,
};

fn view(value: &str) -> SonalloyStringView {
    SonalloyStringView {
        data: value.as_ptr().cast(),
        length: value.len(),
    }
}

fn spec() -> SonalloyProcessSpec {
    SonalloyProcessSpec {
        sample_rate: 48_000.0,
        max_block_size: 64,
        input_channels: 0,
        output_channels: 2,
    }
}

fn context(frame: u64) -> SonalloyProcessContext {
    let frame_f64 = f64::from(u32::try_from(frame).expect("test frame fits u32"));
    SonalloyProcessContext {
        absolute_frame: frame,
        tempo_bpm: 120.0,
        beat_position: frame_f64 * 120.0 / (60.0 * 48_000.0),
        bar_position: frame_f64 / (4.0 * 48_000.0),
        time_signature_numerator: 4,
        time_signature_denominator: 4,
        transport_state: 1,
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn c_api_lifecycle_process_update_and_reclaim() {
    let json_a = include_str!("../../../testdata/instruments/basic-poly-synth.json");
    let mut compiled = ptr::null_mut::<SonalloyCompiledInstrument>();
    let mut diagnostics = ptr::null_mut();
    assert_eq!(
        sonalloy_compile_json(
            view(json_a),
            view("../../../testdata/instruments"),
            spec(),
            &raw mut compiled,
            &raw mut diagnostics,
        ),
        SonalloyResult::Ok
    );
    sonalloy_capi::sonalloy_diagnostics_destroy(diagnostics);

    let mut runtime = ptr::null_mut();
    assert_eq!(
        sonalloy_runtime_create(compiled, &raw mut runtime),
        SonalloyResult::Ok
    );
    assert_eq!(sonalloy_runtime_state(runtime), 0);
    assert_eq!(
        sonalloy_runtime_activate(runtime),
        SonalloyResult::InvalidState
    );
    assert_eq!(
        sonalloy_capi::sonalloy_runtime_prepare(runtime, spec()),
        SonalloyResult::Ok
    );
    assert_eq!(sonalloy_runtime_state(runtime), 1);

    let mut left = [0.0_f32; 64];
    let mut right = [0.0_f32; 64];
    let mut output = [left.as_mut_ptr(), right.as_mut_ptr()];
    let context_zero = context(0);
    let note_on = SonalloyEvent {
        sample_offset: 0,
        event_type: 1,
        note_id: 1,
        parameter_catalog_revision: 0,
        parameter_handle: 0,
        note_number: 60,
        velocity: 110,
        bool_value: 0,
        reserved: 0,
        value: 0.0,
        duration_frames: 0,
        start_value: 0.0,
    };
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            &raw const note_on,
            1,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidState
    );
    assert_eq!(sonalloy_runtime_activate(runtime), SonalloyResult::Ok);
    assert_eq!(sonalloy_runtime_state(runtime), 2);
    let mut aliased_output = [left.as_mut_ptr(), left.as_mut_ptr()];
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            ptr::null(),
            0,
            aliased_output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    let input_alias = [left.as_ptr()];
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            input_alias.as_ptr(),
            1,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            65,
        ),
        SonalloyResult::InvalidArgument
    );
    let mut partially_overlapping_output_storage = [0.0_f32; 65];
    let mut partially_overlapping_output = [
        partially_overlapping_output_storage.as_mut_ptr(),
        partially_overlapping_output_storage
            .as_mut_ptr()
            .wrapping_add(1),
    ];
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            ptr::null(),
            0,
            partially_overlapping_output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    let mut partially_overlapping_input_output_storage = [0.0_f32; 65];
    let partially_overlapping_input = [partially_overlapping_input_output_storage.as_ptr()];
    let mut partially_overlapping_input_output = [
        partially_overlapping_input_output_storage
            .as_mut_ptr()
            .wrapping_add(1),
        right.as_mut_ptr(),
    ];
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            partially_overlapping_input.as_ptr(),
            1,
            partially_overlapping_input_output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            ptr::null(),
            1,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    let invalid_event = SonalloyEvent {
        event_type: 99,
        ..note_on
    };
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            &raw const invalid_event,
            1,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidArgument
    );
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            &raw const note_on,
            1,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::Ok
    );
    assert!(
        left.iter()
            .chain(&right)
            .any(|sample| sample.abs() > 1.0e-6)
    );

    let json_b = json_a.replace("\"gain_db\": -14.0", "\"gain_db\": -8.0");
    let mut compiled_b = ptr::null_mut::<SonalloyCompiledInstrument>();
    let mut diagnostics_b = ptr::null_mut();
    assert_eq!(
        sonalloy_compile_json(
            view(&json_b),
            view("../../../testdata/instruments"),
            spec(),
            &raw mut compiled_b,
            &raw mut diagnostics_b,
        ),
        SonalloyResult::Ok
    );
    sonalloy_capi::sonalloy_diagnostics_destroy(diagnostics_b);

    let mut update = ptr::null_mut();
    assert_eq!(
        sonalloy_update_prepare(compiled_b, spec(), &raw mut update),
        SonalloyResult::Ok
    );
    let mut outcome = SonalloyPublishOutcome {
        generation_id: 0,
        parameter_catalog_revision: 0,
        reported_latency_frames: 0,
        required_input_channels: 0,
    };
    assert_eq!(
        sonalloy_runtime_publish(runtime, update, &raw mut outcome),
        SonalloyResult::Ok
    );
    assert_eq!(outcome.generation_id, 2);
    sonalloy_update_destroy(update);

    let note_off = SonalloyEvent {
        event_type: 2,
        ..note_on
    };
    let note_on_b = SonalloyEvent {
        note_id: 2,
        note_number: 67,
        ..note_on
    };
    let update_events = [note_off, note_on_b];
    let context_64 = context(64);
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_64,
            update_events.as_ptr(),
            2,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::Ok
    );
    assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));

    let context_128 = context(128);
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_128,
            ptr::null(),
            0,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::Ok
    );
    let audible_peak = left.iter().chain(&right).copied().fold(0.0_f32, f32::max);
    assert!(audible_peak > 1.0e-3);

    let mut gain_handle = 0;
    assert_eq!(
        sonalloy_capi::sonalloy_compiled_parameter_handle(
            compiled,
            view("layer.body.gain"),
            &raw mut gain_handle,
        ),
        SonalloyResult::Ok
    );
    let mut gain_descriptor = sonalloy_capi::SonalloyParameterDescriptor {
        id: SonalloyStringView {
            data: ptr::null(),
            length: 0,
        },
        owner_kind: 0,
        owner_index: 0,
        owner_sub_index: 0,
        owner_axis: 0,
        unit: 0,
        scale: 0,
        min: 0.0,
        max: 0.0,
        default: 0.0,
        smoothing_seconds: 0.0,
    };
    assert_eq!(
        sonalloy_capi::sonalloy_compiled_parameter_descriptor(
            compiled,
            gain_handle,
            &raw mut gain_descriptor,
        ),
        SonalloyResult::Ok
    );
    let mut to = 0.0;
    assert_eq!(
        sonalloy_capi::sonalloy_compiled_parameter_normalize(
            compiled,
            gain_handle,
            gain_descriptor.min,
            &raw mut to,
        ),
        SonalloyResult::Ok
    );
    let gain_ramp = SonalloyEvent {
        event_type: 8,
        parameter_catalog_revision: outcome.parameter_catalog_revision,
        parameter_handle: gain_handle,
        value: to,
        duration_frames: 64,
        ..note_on
    };
    let context_192 = context(192);
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_192,
            &raw const gain_ramp,
            1,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::Ok
    );
    let context_256 = context(256);
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_256,
            ptr::null(),
            0,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::Ok
    );
    let silenced_peak = left.iter().chain(&right).copied().fold(0.0_f32, f32::max);
    assert!(silenced_peak.is_finite());
    assert!(silenced_peak * 10.0 < audible_peak);

    assert_eq!(sonalloy_runtime_reset(runtime), SonalloyResult::Ok);
    let mut reclaimable = ptr::null_mut();
    assert_eq!(
        sonalloy_runtime_take_reclaimable(runtime, &raw mut reclaimable),
        SonalloyResult::Ok
    );
    assert!(!reclaimable.is_null());
    let start = Arc::new(Barrier::new(2));
    let control_start = Arc::clone(&start);
    let reclaimable_address = reclaimable as usize;
    let control_thread = thread::spawn(move || {
        control_start.wait();
        sonalloy_reclaimable_destroy(reclaimable_address as *mut _);
    });
    start.wait();
    let mut next_reclaimable = ptr::null_mut();
    assert_eq!(
        sonalloy_runtime_take_reclaimable(runtime, &raw mut next_reclaimable),
        SonalloyResult::Ok
    );
    assert!(next_reclaimable.is_null());
    control_thread.join().expect("control reclaim completed");
    sonalloy_reclaimable_destroy(reclaimable);
    assert_eq!(sonalloy_runtime_deactivate(runtime), SonalloyResult::Ok);
    assert_eq!(sonalloy_runtime_state(runtime), 1);
    assert_eq!(
        sonalloy_runtime_process(
            runtime,
            &raw const context_zero,
            ptr::null(),
            0,
            ptr::null(),
            0,
            output.as_mut_ptr(),
            2,
            64,
        ),
        SonalloyResult::InvalidState
    );
    sonalloy_runtime_destroy(runtime);
    sonalloy_compiled_destroy(compiled);
    sonalloy_compiled_destroy(compiled_b);
}

#[test]
#[allow(clippy::too_many_lines)]
fn reclaimable_slots_are_destroyed_concurrently_with_process_and_take() {
    const UPDATE_COUNT: usize = 8;
    let json_a = include_str!("../../../testdata/instruments/basic-poly-synth.json");
    let mut compiled = ptr::null_mut::<SonalloyCompiledInstrument>();
    let mut diagnostics = ptr::null_mut();
    assert_eq!(
        sonalloy_compile_json(
            view(json_a),
            view("../../../testdata/instruments"),
            spec(),
            &raw mut compiled,
            &raw mut diagnostics,
        ),
        SonalloyResult::Ok
    );
    sonalloy_capi::sonalloy_diagnostics_destroy(diagnostics);
    let json_b = json_a.replace("\"gain_db\": -14.0", "\"gain_db\": -8.0");
    let mut compiled_b = ptr::null_mut::<SonalloyCompiledInstrument>();
    let mut diagnostics_b = ptr::null_mut();
    assert_eq!(
        sonalloy_compile_json(
            view(&json_b),
            view("../../../testdata/instruments"),
            spec(),
            &raw mut compiled_b,
            &raw mut diagnostics_b,
        ),
        SonalloyResult::Ok
    );
    sonalloy_capi::sonalloy_diagnostics_destroy(diagnostics_b);

    let mut runtime = ptr::null_mut();
    assert_eq!(
        sonalloy_runtime_create(compiled, &raw mut runtime),
        SonalloyResult::Ok
    );
    assert_eq!(
        sonalloy_capi::sonalloy_runtime_prepare(runtime, spec()),
        SonalloyResult::Ok
    );
    assert_eq!(sonalloy_runtime_activate(runtime), SonalloyResult::Ok);

    let mut updates = Vec::with_capacity(UPDATE_COUNT);
    for _ in 0..UPDATE_COUNT {
        let mut update = ptr::null_mut();
        assert_eq!(
            sonalloy_update_prepare(compiled_b, spec(), &raw mut update),
            SonalloyResult::Ok
        );
        updates.push(update as usize);
    }

    let (sender, receiver) = mpsc::channel::<usize>();
    let start = Arc::new(Barrier::new(2));
    let audio_start = Arc::clone(&start);
    let audio_runtime = runtime as usize;
    let audio_thread = thread::spawn(move || {
        audio_start.wait();
        let runtime = audio_runtime as *mut _;
        let mut left = [0.0_f32; 64];
        let mut right = [0.0_f32; 64];
        let mut output = [left.as_mut_ptr(), right.as_mut_ptr()];
        let mut frame = 0_u64;
        let mut consumed_updates = Vec::with_capacity(UPDATE_COUNT);
        for update in updates {
            let mut outcome = SonalloyPublishOutcome {
                generation_id: 0,
                parameter_catalog_revision: 0,
                reported_latency_frames: 0,
                required_input_channels: 0,
            };
            assert_eq!(
                sonalloy_runtime_publish(runtime, update as *mut _, &raw mut outcome),
                SonalloyResult::Ok
            );
            consumed_updates.push(update);
            for _ in 0..4 {
                let context = context(frame);
                assert_eq!(
                    sonalloy_runtime_process(
                        runtime,
                        &raw const context,
                        ptr::null(),
                        0,
                        ptr::null(),
                        0,
                        output.as_mut_ptr(),
                        2,
                        64,
                    ),
                    SonalloyResult::Ok
                );
                frame += 64;
                let mut reclaimable = ptr::null_mut();
                assert_eq!(
                    sonalloy_runtime_take_reclaimable(runtime, &raw mut reclaimable),
                    SonalloyResult::Ok
                );
                if !reclaimable.is_null() {
                    sender
                        .send(reclaimable as usize)
                        .expect("control thread receives reclaimable");
                }
            }
        }
        consumed_updates
    });

    start.wait();
    let mut destroyed = 0_usize;
    for reclaimable in receiver {
        sonalloy_reclaimable_destroy(reclaimable as *mut _);
        destroyed += 1;
    }
    let consumed_updates = audio_thread.join().expect("audio thread completes");
    assert_eq!(destroyed, UPDATE_COUNT);
    for update in consumed_updates {
        sonalloy_update_destroy(update as *mut _);
    }
    assert_eq!(sonalloy_runtime_deactivate(runtime), SonalloyResult::Ok);
    sonalloy_runtime_destroy(runtime);
    sonalloy_compiled_destroy(compiled);
    sonalloy_compiled_destroy(compiled_b);
}
