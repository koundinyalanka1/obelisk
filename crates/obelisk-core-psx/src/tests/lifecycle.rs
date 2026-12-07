use super::*;
use std::cell::Cell;

thread_local! {
    static COUNTS: Cell<[usize; 5]> = const { Cell::new([0; 5]) };
    static ACTION: Cell<(usize, u8)> = const { Cell::new((usize::MAX, 0)) };
}

unsafe extern "C" fn environment(command: c_uint, _: *mut c_void) -> bool {
    matches!(
        command,
        ENVIRONMENT_SET_SUPPORT_NO_GAME | ENVIRONMENT_SET_PIXEL_FORMAT
    )
}

unsafe extern "C" fn reject_format(command: c_uint, _: *mut c_void) -> bool {
    command == ENVIRONMENT_SET_SUPPORT_NO_GAME
}

fn callback(stage: usize) {
    let mut counts = COUNTS.get();
    counts[stage] += 1;
    COUNTS.set(counts);
    let (at, action) = ACTION.get();
    if at == stage {
        // Disarm before re-entry so a broken run guard fails counts, not the stack.
        ACTION.set((usize::MAX, 0));
        match action {
            1 => retro_unload_game(),
            2 => retro_deinit(),
            3 => retro_set_environment(Some(environment)),
            4 => retro_run(),
            _ => {}
        }
    }
}

unsafe extern "C" fn poll() {
    callback(0);
}

unsafe extern "C" fn input(_: c_uint, _: c_uint, _: c_uint, _: c_uint) -> i16 {
    callback(1);
    0
}

unsafe extern "C" fn video(_: *const c_void, _: c_uint, _: c_uint, _: usize) {
    callback(2);
}

unsafe extern "C" fn batch(_: *const i16, frames: usize) -> usize {
    callback(3);
    frames
}

unsafe extern "C" fn sample(_: i16, _: i16) {
    callback(4);
}

fn load(single_sample: bool) {
    retro_deinit();
    retro_set_environment(Some(environment));
    retro_set_video_refresh(Some(video));
    retro_set_input_poll(Some(poll));
    retro_set_input_state(Some(input));
    retro_set_audio_sample(Some(sample));
    if !single_sample {
        retro_set_audio_sample_batch(Some(batch));
    }
    retro_init();
    assert!(unsafe { retro_load_game(ptr::null()) });
    COUNTS.set([0; 5]);
    ACTION.set((usize::MAX, 0));
}

#[test]
fn diagnostic_cancels_at_each_callback_boundary() {
    let _serial = LIFECYCLE.lock().unwrap();
    for action in 1..=3 {
        for stage in 0..5 {
            load(stage == 4);
            ACTION.set((stage, action));
            retro_run();
            let expected =
                std::array::from_fn(|i| usize::from(i <= stage && (stage != 4 || i != 3)));
            assert_eq!(COUNTS.get(), expected, "action {action}, stage {stage}");
            retro_run();
            assert_eq!(COUNTS.get(), expected, "cancelled session ran again");
            retro_deinit();
        }
    }
}

#[test]
fn diagnostic_nested_run_is_ignored_and_next_frame_recovers() {
    let _serial = LIFECYCLE.lock().unwrap();
    for stage in 0..5 {
        load(stage == 4);
        ACTION.set((stage, 4));
        retro_run();
        let expected = if stage == 4 {
            [1, 1, 1, 0, 800]
        } else {
            [1, 1, 1, 1, 0]
        };
        assert_eq!(COUNTS.get(), expected, "nested run at stage {stage}");
        retro_run();
        assert_eq!(COUNTS.get(), expected.map(|n| n * 2));
        retro_deinit();
    }
}

#[test]
fn environment_replacement_requires_fresh_diagnostic_load() {
    let _serial = LIFECYCLE.lock().unwrap();
    let environments: [Environment; 3] = [Some(environment), Some(reject_format), None];
    for (i, replacement) in environments.into_iter().enumerate() {
        load(false);
        retro_set_environment(replacement);
        retro_run();
        assert_eq!(COUNTS.get(), [0; 5]);
        assert_eq!(unsafe { retro_load_game(ptr::null()) }, i == 0);
        retro_deinit();
        retro_set_environment(replacement);
        assert!(
            !unsafe { retro_load_game(ptr::null()) },
            "replacement initialized a cold core"
        );
        retro_deinit();
    }
}
