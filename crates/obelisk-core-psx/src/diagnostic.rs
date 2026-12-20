use super::{Callbacks, FPS, Phase, SAMPLE_RATE, SIDE, hardware, runtime};
use std::sync::atomic::{AtomicBool, Ordering};

const LEN: usize = (SIDE * SIDE) as usize;
const STEREO_FRAMES: usize = (SAMPLE_RATE / FPS) as usize;

#[repr(C, align(64))]
struct Tile([u32; LEN]);

static FRAME: Tile = {
    let mut pixels = [0; LEN];
    let mut i = 0;
    while i < LEN {
        let x = i as u32 % SIDE;
        let y = i as u32 / SIDE;
        pixels[i] = ((x * 0x55) << 16) | ((y * 0x55) << 8) | 0x33;
        i += 1;
    }
    Tile(pixels)
};
static SILENCE: [i16; STEREO_FRAMES * 2] = [0; STEREO_FRAMES * 2];

const _: () = assert!(size_of::<Tile>() == 64 && align_of::<Tile>() == 64);

// Keep the guard outside Runtime: deinit/reload inside a callback must not
// permit a nested frame while the old invocation is still on the stack.
static RUNNING: AtomicBool = AtomicBool::new(false);

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

fn current(epoch: u64) -> bool {
    let rt = runtime();
    rt.epoch == epoch && rt.phase == Phase::Loaded && rt.session.is_none()
}

pub(super) fn run(callbacks: Callbacks, epoch: u64, hardware_frame: Option<hardware::Token>) {
    if RUNNING.swap(true, Ordering::Acquire) {
        return;
    }
    let _running = Running;
    if !current(epoch) {
        return;
    }
    unsafe {
        if let Some(poll) = callbacks.poll {
            poll();
        }
        if !current(epoch) {
            return;
        }
        if let Some(input) = callbacks.input {
            input(0, 1, 0, 0);
        }
        if !current(epoch) {
            return;
        }
        if let Some(video) = callbacks.video {
            if let Some(token) = hardware_frame {
                hardware::frame(token, video);
            } else {
                video(
                    FRAME.0.as_ptr().cast(),
                    SIDE,
                    SIDE,
                    SIDE as usize * size_of::<u32>(),
                );
            }
        }
        if !current(epoch) {
            return;
        }
        if let Some(batch) = callbacks.batch {
            batch(SILENCE.as_ptr(), STEREO_FRAMES);
        } else if let Some(sample) = callbacks.audio {
            for _ in 0..STEREO_FRAMES {
                sample(0, 0);
                if !current(epoch) {
                    return;
                }
            }
        }
    }
}
