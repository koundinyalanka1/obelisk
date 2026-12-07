use core::ffi::{CStr, c_char, c_uint, c_void};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use obelisk_abi::raw::{
    API_VERSION, AudioSample, AudioSampleBatch, ENVIRONMENT_SET_PIXEL_FORMAT,
    ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS, ENVIRONMENT_SET_SUPPORT_NO_GAME, Environment, InputPoll,
    InputState, MEMORY_SYSTEM_RAM, PIXEL_FORMAT_XRGB8888, REGION_NTSC, RetroGameGeometry,
    RetroGameInfo, RetroSystemAvInfo, RetroSystemInfo, RetroSystemTiming, VideoRefresh,
};
use vfs::FrontendVfs;

#[cfg(feature = "diagnostic")]
mod diagnostic;
#[cfg(feature = "diagnostic")]
mod hardware;
#[cfg(feature = "diagnostic")]
mod negotiation;
mod playstation;
mod vfs;

#[cfg(test)]
mod tests;

const SIDE: u32 = 4;
const FPS: u32 = 60;
const SAMPLE_RATE: u32 = 48_000;

#[derive(Clone, Copy, Default)]
struct Callbacks {
    environment: Environment,
    video: VideoRefresh,
    audio: AudioSample,
    batch: AudioSampleBatch,
    poll: InputPoll,
    input: InputState,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Cold,
    Ready,
    Probing,
    Negotiating,
    Loaded,
}

#[derive(Default)]
struct Runtime {
    callbacks: Callbacks,
    vfs: Option<FrontendVfs>,
    ps1: Option<Arc<playstation::Session>>,
    #[cfg(feature = "diagnostic")]
    hardware: hardware::VideoState,
    phase: Phase,
    epoch: u64,
    no_game_accepted: bool,
}

impl Runtime {
    fn take_ps1(&mut self) -> Option<Arc<playstation::Session>> {
        let old = self.ps1.take();
        if let Some(session) = &old {
            session.cancel_frame();
        }
        old
    }
}

static RUNTIME: std::sync::LazyLock<Mutex<Runtime>> = std::sync::LazyLock::new(Mutex::default);

fn runtime() -> MutexGuard<'static, Runtime> {
    RUNTIME.lock().unwrap_or_else(PoisonError::into_inner)
}

#[unsafe(no_mangle)]
extern "C" fn retro_api_version() -> c_uint {
    API_VERSION
}

#[unsafe(no_mangle)]
extern "C" fn retro_set_environment(callback: Environment) {
    #[cfg(feature = "diagnostic")]
    let previous;
    let (epoch, old_ps1, old_env) = {
        let mut rt = runtime();
        let old_env = rt.callbacks.environment;
        let old_ps1 = rt.take_ps1();
        rt.callbacks.environment = callback;
        rt.no_game_accepted = false;
        rt.vfs = None;
        #[cfg(feature = "diagnostic")]
        {
            previous = core::mem::take(&mut rt.hardware);
        }
        if matches!(
            rt.phase,
            Phase::Loaded | Phase::Negotiating | Phase::Probing
        ) {
            rt.phase = Phase::Ready;
        }
        rt.epoch = rt.epoch.wrapping_add(1);
        (rt.epoch, old_ps1, old_env)
    };
    #[cfg(feature = "diagnostic")]
    previous.close();
    playstation::unmap(old_ps1, old_env);
    if runtime().epoch != epoch {
        return;
    }
    if let Some(env) = callback {
        let mut achievements = false;
        unsafe {
            env(
                ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS,
                (&raw mut achievements).cast(),
            );
        }
        if runtime().epoch != epoch {
            return;
        }
        let mut enabled = cfg!(feature = "diagnostic");
        let accepted = unsafe { env(ENVIRONMENT_SET_SUPPORT_NO_GAME, (&raw mut enabled).cast()) };
        if runtime().epoch != epoch {
            return;
        }
        let vfs = FrontendVfs::negotiate(env);
        #[cfg(feature = "diagnostic")]
        {
            if runtime().epoch != epoch {
                return;
            }
            hardware::register(env);
        }
        let mut rt = runtime();
        if rt.epoch == epoch {
            rt.no_game_accepted = cfg!(feature = "diagnostic") && accepted;
            rt.vfs = vfs;
        }
    }
}

macro_rules! setter {
    ($name:ident, $field:ident, $ty:ty) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name(callback: $ty) {
            runtime().callbacks.$field = callback;
        }
    };
}

setter!(retro_set_video_refresh, video, VideoRefresh);
setter!(retro_set_audio_sample, audio, AudioSample);
setter!(retro_set_audio_sample_batch, batch, AudioSampleBatch);
setter!(retro_set_input_poll, poll, InputPoll);
setter!(retro_set_input_state, input, InputState);

#[unsafe(no_mangle)]
extern "C" fn retro_init() {
    let mut rt = runtime();
    if rt.phase == Phase::Cold {
        rt.phase = Phase::Ready;
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_deinit() {
    let mut rt = runtime();
    let old_ps1 = rt.take_ps1();
    let env = rt.callbacks.environment;
    #[cfg(feature = "diagnostic")]
    let previous = core::mem::take(&mut rt.hardware);
    *rt = Runtime {
        epoch: rt.epoch.wrapping_add(1),
        ..Runtime::default()
    };
    drop(rt);
    #[cfg(feature = "diagnostic")]
    previous.close();
    playstation::unmap(old_ps1, env);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn retro_get_system_info(info: *mut RetroSystemInfo) {
    if !info.is_null() {
        unsafe {
            info.write(RetroSystemInfo {
                library_name: c"Obelisk PSX".as_ptr(),
                library_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
                valid_extensions: c"exe".as_ptr(),
                need_fullpath: true,
                block_extract: false,
            });
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn retro_get_system_av_info(info: *mut RetroSystemAvInfo) {
    if info.is_null() {
        return;
    }
    let (w, h, ratio, fps, rate) = if runtime().ps1.is_some() {
        (
            ps1_core::WIDTH as u32,
            ps1_core::HEIGHT as u32,
            4.0 / 3.0,
            ps1_core::FRAME_RATE,
            ps1_core::AUDIO_HZ,
        )
    } else {
        (SIDE, SIDE, 1.0, f64::from(FPS), SAMPLE_RATE)
    };
    unsafe {
        info.write(RetroSystemAvInfo {
            geometry: RetroGameGeometry {
                base_width: w,
                base_height: h,
                max_width: w,
                max_height: h,
                aspect_ratio: ratio,
            },
            timing: RetroSystemTiming {
                fps,
                sample_rate: rate.into(),
            },
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn retro_load_game(game: *const RetroGameInfo) -> bool {
    if let Some(game) = unsafe { game.as_ref() } {
        return !game.path.is_null() && playstation::load(unsafe { CStr::from_ptr(game.path) });
    }
    if !cfg!(feature = "diagnostic") {
        return false;
    }
    let (env, epoch) = {
        let mut rt = runtime();
        if rt.phase != Phase::Ready || !rt.no_game_accepted || rt.callbacks.video.is_none() {
            return false;
        }
        let Some(env) = rt.callbacks.environment else {
            return false;
        };
        rt.phase = Phase::Negotiating;
        (env, rt.epoch)
    };
    #[cfg(feature = "diagnostic")]
    let Some(hardware) = hardware::request(env, epoch) else {
        return false;
    };
    #[cfg(not(feature = "diagnostic"))]
    let hardware = false;
    let mut format = PIXEL_FORMAT_XRGB8888;
    let accepted =
        hardware || unsafe { env(ENVIRONMENT_SET_PIXEL_FORMAT, (&raw mut format).cast()) };
    let mut rt = runtime();
    if rt.epoch != epoch || rt.phase != Phase::Negotiating {
        return false;
    }
    rt.phase = if accepted {
        Phase::Loaded
    } else {
        Phase::Ready
    };
    accepted
}

#[unsafe(no_mangle)]
extern "C" fn retro_load_game_special(_: c_uint, _: *const RetroGameInfo, _: usize) -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn retro_unload_game() {
    let mut rt = runtime();
    let old_ps1 = rt.take_ps1();
    let env = rt.callbacks.environment;
    if rt.phase != Phase::Cold {
        rt.epoch = rt.epoch.wrapping_add(1);
        rt.phase = Phase::Ready;
    }
    #[cfg(feature = "diagnostic")]
    let previous = core::mem::take(&mut rt.hardware);
    drop(rt);
    #[cfg(feature = "diagnostic")]
    previous.close();
    playstation::unmap(old_ps1, env);
}

#[unsafe(no_mangle)]
extern "C" fn retro_run() {
    let rt = runtime();
    if rt.phase != Phase::Loaded {
        return;
    }
    let callbacks = rt.callbacks;
    if let Some(session) = &rt.ps1 {
        let session = Arc::clone(session);
        let token = session.generation();
        drop(rt);
        session.run(callbacks, token);
    } else {
        #[cfg(feature = "diagnostic")]
        {
            let epoch = rt.epoch;
            let token = rt.hardware.token(rt.epoch);
            drop(rt);
            diagnostic::run(callbacks, epoch, token);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_reset() {
    let session = runtime().ps1.clone();
    if let Some(session) = session {
        session.reset();
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_set_controller_port_device(_: c_uint, _: c_uint) {}

#[unsafe(no_mangle)]
extern "C" fn retro_get_region() -> c_uint {
    REGION_NTSC
}

#[unsafe(no_mangle)]
extern "C" fn retro_serialize_size() -> usize {
    0
}

#[unsafe(no_mangle)]
extern "C" fn retro_serialize(_: *mut c_void, _: usize) -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn retro_unserialize(_: *const c_void, _: usize) -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn retro_cheat_reset() {}

#[unsafe(no_mangle)]
extern "C" fn retro_cheat_set(_: c_uint, _: bool, _: *const c_char) {}

#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_data(id: c_uint) -> *mut c_void {
    if id != MEMORY_SYSTEM_RAM {
        return core::ptr::null_mut();
    }
    runtime()
        .ps1
        .as_ref()
        .map_or(core::ptr::null_mut(), |s| s.ram())
}

#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_size(id: c_uint) -> usize {
    if id == MEMORY_SYSTEM_RAM && runtime().ps1.is_some() {
        ps1_core::RAM_SIZE
    } else {
        0
    }
}
