use super::{Callbacks, Phase, runtime};
use core::ffi::{CStr, c_void};
use core::ptr;
use obelisk_abi::raw::{
    ENVIRONMENT_SET_MEMORY_MAPS, ENVIRONMENT_SET_MESSAGE, ENVIRONMENT_SET_PIXEL_FORMAT,
    EnvironmentFn, MEMDESC_SYSTEM_RAM, PIXEL_FORMAT_XRGB8888, RetroMemoryDescriptor,
    RetroMemoryMap, RetroMessage,
};
use obelisk_media::{Console, Content, identify, open_content};
use ps1_core::{HEIGHT, Halt, MAX_AUDIO_FRAMES, Machine, PIXELS, RAM_SIZE, WIDTH};
use std::io::Write;
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

static SILENCE: [i16; MAX_AUDIO_FRAMES * 2] = [0; MAX_AUDIO_FRAMES * 2];

struct Guest {
    machine: Machine,
    pixels: Box<[u32; PIXELS]>,
}

pub(super) struct Session {
    guest: Mutex<Guest>,
    generation: AtomicU64,
    running: AtomicBool,
}

struct Running<'a>(&'a AtomicBool);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Session {
    pub(super) fn new(machine: Machine) -> Option<Arc<Self>> {
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(PIXELS).ok()?;
        pixels.resize(PIXELS, 0);
        let pixels = pixels.into_boxed_slice().try_into().ok()?;
        Some(Arc::new(Self {
            guest: Mutex::new(Guest { machine, pixels }),
            generation: AtomicU64::new(0),
            running: AtomicBool::new(false),
        }))
    }

    fn guest(&self) -> MutexGuard<'_, Guest> {
        self.guest.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(super) fn ram(&self) -> *mut c_void {
        self.guest().machine.ram_ptr().cast()
    }
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub(super) fn cancel_frame(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    pub(super) fn reset(&self) {
        let mut guest = self.guest();
        self.cancel_frame();
        guest.machine.reset();
    }

    pub(super) fn run(&self, cb: Callbacks, token: u64) {
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let _running = Running(&self.running);
        if self.generation() != token {
            return;
        }
        if let Some(poll) = cb.poll {
            unsafe {
                poll();
            }
        }
        let (pixels, halt, audio_frames) = {
            let mut guest = self.guest();
            if self.generation() != token {
                return;
            }
            let Guest { machine, pixels } = &mut *guest;
            let halt = machine.run_frame();
            machine.scanout(pixels);
            (pixels.as_ptr(), halt, machine.audio_frames())
        };
        if let (Some(halt), Some(env)) = (halt, cb.environment)
            && self.generation() == token
        {
            report_halt(env, halt);
        }
        if self.generation() != token {
            return;
        }
        if let Some(video) = cb.video {
            unsafe {
                video(
                    pixels.cast(),
                    WIDTH as u32,
                    HEIGHT as u32,
                    WIDTH * size_of::<u32>(),
                );
            }
        }
        if self.generation() != token {
            return;
        }
        if let Some(batch) = cb.batch {
            unsafe {
                batch(SILENCE.as_ptr(), audio_frames);
            }
        } else if let Some(sample) = cb.audio {
            for _ in 0..audio_frames {
                if self.generation() != token {
                    break;
                }
                unsafe {
                    sample(0, 0);
                }
            }
        }
    }
}

fn message(env: EnvironmentFn, text: &CStr) {
    let mut msg = RetroMessage {
        msg: text.as_ptr(),
        frames: 180,
    };
    unsafe {
        env(ENVIRONMENT_SET_MESSAGE, (&raw mut msg).cast());
    }
}

fn report_halt(env: EnvironmentFn, halt: Halt) {
    let mut bytes = [0u8; 128];
    let mut dst = &mut bytes[..127];
    let written = match halt {
        Halt::Exception { pc, code } => {
            write!(dst, "PS1 halted: exception {code} at guest PC {pc:#010x}.")
        }
        Halt::Unsupported { pc } => write!(
            dst,
            "PS1 halted: unsupported instruction or device at guest PC {pc:#010x}."
        ),
    };
    if written.is_ok()
        && let Ok(text) = CStr::from_bytes_until_nul(&bytes)
    {
        message(env, text);
    }
}

fn memory_map(env: EnvironmentFn, session: Option<&Session>) {
    let descriptor = session.map(|s| RetroMemoryDescriptor {
        flags: MEMDESC_SYSTEM_RAM,
        ptr: s.ram(),
        offset: 0,
        start: 0,
        select: 0,
        disconnect: 0,
        len: RAM_SIZE,
        addrspace: ptr::null(),
    });
    let mut map = RetroMemoryMap {
        descriptors: descriptor.as_ref().map_or(ptr::null(), ptr::from_ref),
        num_descriptors: u32::from(descriptor.is_some()),
    };
    unsafe {
        env(ENVIRONMENT_SET_MEMORY_MAPS, (&raw mut map).cast());
    }
}

pub(super) fn unmap(session: Option<Arc<Session>>, env: Option<EnvironmentFn>) {
    if session.is_some()
        && let Some(env) = env
    {
        memory_map(env, None);
    }
    drop(session);
}

fn probing(epoch: u64) -> bool {
    let rt = runtime();
    rt.epoch == epoch && rt.phase == Phase::Probing
}

enum Candidate {
    Homebrew(Arc<Session>),
    Disc(Console),
}

pub(super) fn load(path: &CStr) -> bool {
    if path.is_empty() || path.to_bytes().len() > 16 * 1024 {
        return false;
    }
    let (vfs, env, epoch) = {
        let mut rt = runtime();
        let (Phase::Ready, Some(vfs), Some(env)) = (rt.phase, rt.vfs, rt.callbacks.environment)
        else {
            return false;
        };
        rt.phase = Phase::Probing;
        (vfs, env, rt.epoch)
    };
    let result = std::panic::catch_unwind(|| match open_content(&vfs, path).ok()? {
        Content::PsxExe(mut file) => Some(Candidate::Homebrew(Session::new(
            Machine::load(&mut file).ok()?,
        )?)),
        Content::Disc(mut disc) => Some(Candidate::Disc(identify(&mut disc).ok()?)),
    })
    .ok()
    .flatten();
    if !probing(epoch) {
        return false;
    }
    match result {
        Some(Candidate::Homebrew(session)) => {
            let has_video = runtime().callbacks.video.is_some();
            let mut format = PIXEL_FORMAT_XRGB8888;
            if has_video && unsafe { env(ENVIRONMENT_SET_PIXEL_FORMAT, (&raw mut format).cast()) } {
                {
                    let mut rt = runtime();
                    if rt.epoch != epoch || rt.phase != Phase::Probing {
                        return false;
                    }
                    rt.ps1 = Some(Arc::clone(&session));
                    rt.phase = Phase::Loaded;
                }
                memory_map(env, Some(&session));
                let rt = runtime();
                return rt.phase == Phase::Loaded
                    && rt.ps1.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session));
            }
        }
        Some(Candidate::Disc(console)) => message(
            env,
            match console {
                Console::Ps1 => c"PS1 disc identified; PS1 disc boot is not implemented.",
                Console::Ps2 => c"PS2 disc identified; PS2 emulation is not implemented.",
            },
        ),
        None => {}
    }
    let mut rt = runtime();
    if rt.epoch == epoch && rt.phase == Phase::Probing {
        rt.phase = Phase::Ready;
    }
    false
}
