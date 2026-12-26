use core::ffi::{CStr, c_char, c_uint, c_void};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use obelisk_abi::raw::{
    API_VERSION, AudioSample, AudioSampleBatch, DEVICE_JOYPAD, ENVIRONMENT_SET_PIXEL_FORMAT,
    ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS, ENVIRONMENT_SET_SUPPORT_NO_GAME, Environment, InputPoll,
    InputState, MEMORY_SAVE_RAM, MEMORY_SYSTEM_RAM, PIXEL_FORMAT_XRGB8888, REGION_NTSC,
    RetroGameGeometry, RetroGameInfo, RetroSystemAvInfo, RetroSystemInfo, RetroSystemTiming,
    VideoRefresh,
};
use vfs::FrontendVfs;

mod devices;
#[cfg(feature = "diagnostic")]
mod diagnostic;
mod firmware;
#[cfg(feature = "diagnostic")]
mod hardware;
mod input;
#[cfg(feature = "diagnostic")]
mod negotiation;
mod playstation;
mod playstation_video;
#[cfg(not(target_os = "ios"))]
mod playstation_vulkan;
pub mod ps1;
pub mod ps2;
mod vfs;
#[cfg(any(not(target_os = "ios"), feature = "diagnostic"))]
mod vulkan_context;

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

/// Two native controllers by default. PS2 frontends may explicitly
/// attach six extra pads to the remaining sockets of two multitaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ports([c_uint; 8]);

impl Default for Ports {
    fn default() -> Self {
        Self([DEVICE_JOYPAD, DEVICE_JOYPAD, 0, 0, 0, 0, 0, 0])
    }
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
    session: Option<Arc<playstation::Session>>,
    #[cfg(feature = "diagnostic")]
    hardware: hardware::VideoState,
    phase: Phase,
    epoch: u64,
    no_game_accepted: bool,
    ports: Ports,
}

impl Runtime {
    fn take_session(&mut self) -> Option<Arc<playstation::Session>> {
        let old = self.session.take();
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
    let (epoch, old_session, old_env) = {
        let mut rt = runtime();
        let old_env = rt.callbacks.environment;
        let old_session = rt.take_session();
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
        (rt.epoch, old_session, old_env)
    };
    #[cfg(feature = "diagnostic")]
    previous.close();
    playstation::unmap(old_session, old_env);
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
        let mut enabled = true;
        let accepted = unsafe { env(ENVIRONMENT_SET_SUPPORT_NO_GAME, (&raw mut enabled).cast()) };
        if runtime().epoch != epoch {
            return;
        }
        let vfs = FrontendVfs::negotiate(env);
        if runtime().epoch != epoch {
            return;
        }
        firmware::register_options(env);
        if runtime().epoch != epoch {
            return;
        }
        input::register(env);
        let mut rt = runtime();
        if rt.epoch == epoch {
            rt.no_game_accepted = accepted;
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
    let old_session = rt.take_session();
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
    playstation::unmap(old_session, env);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn retro_get_system_info(info: *mut RetroSystemInfo) {
    if !info.is_null() {
        unsafe {
            info.write(RetroSystemInfo {
                library_name: c"Obelisk PSX".as_ptr(),
                library_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
                valid_extensions: c"exe|elf|cue|chd|iso|cso|zso|bin|m3u".as_ptr(),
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
    let session = runtime().session.clone();
    if let Some(session) = session {
        unsafe {
            info.write(session.av_info());
        }
        return;
    }
    let (w, h, ratio, fps, rate) = (SIDE, SIDE, 1.0, f64::from(FPS), SAMPLE_RATE);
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
        return !game.path.is_null()
            && playstation::load(Some(unsafe { CStr::from_ptr(game.path) }));
    }
    if !cfg!(feature = "diagnostic") {
        return playstation::load(None);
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
    let old_session = rt.take_session();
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
    playstation::unmap(old_session, env);
}

#[unsafe(no_mangle)]
extern "C" fn retro_run() {
    let rt = runtime();
    if rt.phase != Phase::Loaded {
        return;
    }
    let callbacks = rt.callbacks;
    if let Some(session) = &rt.session {
        let session = Arc::clone(session);
        let token = session.generation();
        let ports = rt.ports;
        drop(rt);
        session.run(callbacks, ports, token);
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
    let session = runtime().session.clone();
    if let Some(session) = session {
        session.reset();
    }
}

/// Takes effect at the next `retro_run`. PS1 uses only the first two
/// ports. On PS2, ports 2 through 4 and 5 through 7 select extra pads
/// on the first and second connector respectively.
#[unsafe(no_mangle)]
extern "C" fn retro_set_controller_port_device(port: c_uint, device: c_uint) {
    if let Some(slot) = runtime().ports.0.get_mut(port as usize) {
        *slot = device;
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_get_region() -> c_uint {
    let session = runtime().session.clone();
    session.map_or(REGION_NTSC, |s| s.region())
}

#[unsafe(no_mangle)]
extern "C" fn retro_serialize_size() -> usize {
    runtime().session.as_ref().map_or(0, |s| s.state_size())
}

#[unsafe(no_mangle)]
extern "C" fn retro_serialize(data: *mut c_void, size: usize) -> bool {
    if data.is_null() {
        return false;
    }
    let (session, ports) = {
        let rt = runtime();
        (rt.session.clone(), rt.ports)
    };
    session.is_some_and(|s| {
        if size < s.state_size() {
            return false;
        }
        // The frontend supplies a writable buffer for this serialized ABI call.
        let bytes = unsafe { core::slice::from_raw_parts_mut(data.cast(), s.state_size()) };
        s.write_state(bytes, ports)
    })
}

#[unsafe(no_mangle)]
extern "C" fn retro_unserialize(data: *const c_void, size: usize) -> bool {
    if data.is_null() {
        return false;
    }
    let (session, ports) = {
        let rt = runtime();
        (rt.session.clone(), rt.ports)
    };
    session.is_some_and(|s| {
        if size < s.state_size() {
            return false;
        }
        let bytes = unsafe { core::slice::from_raw_parts(data.cast(), s.state_size()) };
        s.read_state(bytes, ports)
    })
}

#[unsafe(no_mangle)]
extern "C" fn retro_cheat_reset() {}

#[unsafe(no_mangle)]
extern "C" fn retro_cheat_set(_: c_uint, _: bool, _: *const c_char) {}

#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_data(id: c_uint) -> *mut c_void {
    let session = runtime().session.clone();
    let Some(session) = session else {
        return core::ptr::null_mut();
    };
    match id {
        MEMORY_SYSTEM_RAM => session.ram(),
        // Memory card 1, which the frontend loads and persists.
        MEMORY_SAVE_RAM => session.card(),
        _ => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
extern "C" fn retro_get_memory_size(id: c_uint) -> usize {
    runtime().session.as_ref().map_or(0, |s| s.memory_size(id))
}
