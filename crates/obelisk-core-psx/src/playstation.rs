pub(super) mod disks;
pub(super) mod state;
pub(super) mod trace;
use super::{Callbacks, Phase, Ports, input, runtime};
use crate::playstation_video::{Filter, Output};
use crate::ps1::{
    AUDIO_HZ, Access, Halt, MAX_AUDIO_FRAMES, MAX_HEIGHT, Machine, Picture, RAM_SIZE, Region,
    Rumble,
};
use crate::vfs::File;
use core::ffi::{CStr, c_void};
use core::ptr;
use obelisk_abi::raw::{
    ENVIRONMENT_SET_GEOMETRY, ENVIRONMENT_SET_MEMORY_MAPS, ENVIRONMENT_SET_MESSAGE,
    ENVIRONMENT_SET_SYSTEM_AV_INFO, EnvironmentFn, MEMDESC_SYSTEM_RAM, RetroGameGeometry,
    RetroMemoryDescriptor, RetroMemoryMap, RetroMessage, RetroSystemAvInfo, RetroSystemTiming,
    SetRumbleState,
};
use obelisk_media::{Console, Content, Disc, DiscPolicy, SectorReader};
use std::io::Write;
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

struct Guest {
    trace: Option<Box<trace::Window>>,
    machine: Machine,
    disks: Option<disks::Disks>,
    output: Output,
    /// The picture size and rate the frontend last heard of.
    reported: Picture,
    /// The motors the frontend last heard of, per port.
    rumbled: [Rumble; 2],
}

impl Guest {
    fn restart_trace(&mut self) {
        if let Some(trace) = &mut self.trace {
            trace.restart();
            *self.machine.triangle_setup_timer() = Some(0);
            self.output.take_stats();
        }
    }
}

fn av_info(picture: Picture, filter: Filter) -> RetroSystemAvInfo {
    RetroSystemAvInfo {
        geometry: geometry(picture, filter),
        timing: RetroSystemTiming {
            fps: picture.field_rate,
            sample_rate: AUDIO_HZ.into(),
        },
    }
}

/// Every mode keeps the 4:3 picture of a television.
fn geometry(picture: Picture, filter: Filter) -> RetroGameGeometry {
    RetroGameGeometry {
        base_width: picture.width as u32,
        base_height: picture.height as u32,
        max_width: filter.max_width(),
        max_height: MAX_HEIGHT as u32,
        aspect_ratio: 4.0 / 3.0,
    }
}

/// What the frontend must hear before a frame: a new rate needs the whole
/// AV info, a new size only the geometry.
enum Change {
    None,
    Geometry(RetroGameGeometry),
    AvInfo(RetroSystemAvInfo),
}

pub(super) struct Session {
    logger: Option<obelisk_abi::raw::LogPrintf>,
    guest: Mutex<Guest>,
    filter: Filter,
    pub(super) region: u32,
    /// A DualShock starts in analog mode.
    analog: bool,
    rumble: Option<SetRumbleState>,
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
    pub(super) fn new(
        mut machine: Machine,
        analog: bool,
        rumble: Option<SetRumbleState>,
        output: Output,
        filter: Filter,
        disks: Option<disks::Disks>,
        logger: Option<obelisk_abi::raw::LogPrintf>,
    ) -> Arc<Self> {
        output.attach(&mut machine);
        *machine.triangle_setup_timer() = logger.map(|_| 0);
        let region = if machine.firmware_region() == Some(Region::Europe) {
            obelisk_abi::raw::REGION_PAL
        } else {
            obelisk_abi::raw::REGION_NTSC
        };
        Arc::new(Self {
            logger,
            filter,
            region,
            analog,
            rumble,
            guest: Mutex::new(Guest {
                trace: logger.map(|_| Box::default()),
                disks,
                reported: machine.picture(),
                machine,
                output,
                rumbled: [Rumble::default(); 2],
            }),
            generation: AtomicU64::new(0),
            running: AtomicBool::new(false),
        })
    }

    #[cfg(not(target_os = "ios"))]
    pub(super) fn before_vulkan_destroy<T>(
        &self,
        context: &Arc<Mutex<super::playstation_vulkan::Context>>,
        detach: impl FnOnce(bool) -> T,
    ) -> T {
        let mut guest = self.guest();
        let owns_context =
            matches!(&guest.output, Output::Vulkan(active) if Arc::ptr_eq(active, context));
        let valid = !owns_context || guest.machine.checkpoint_vram();
        // Detach before releasing the guest so no new draw can slip in.
        detach(valid)
    }

    fn guest(&self) -> MutexGuard<'_, Guest> {
        self.guest.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(super) fn av_info(&self) -> RetroSystemAvInfo {
        av_info(self.guest().reported, self.filter)
    }
    pub(super) fn ram(&self) -> *mut c_void {
        self.guest().machine.ram_ptr().cast()
    }
    pub(super) fn card(&self) -> *mut c_void {
        self.guest().machine.card_ptr().cast()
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
        guest.restart_trace();
    }

    /// Stops any motor the frontend last heard running, on unload.
    fn stop_rumble(&self) {
        let Some(set) = self.rumble else {
            return;
        };
        let told = core::mem::take(&mut self.guest().rumbled);
        for (port, told) in told.into_iter().enumerate() {
            for (effect, strength) in input::rumble_changes(told, Rumble::default())
                .into_iter()
                .flatten()
            {
                unsafe {
                    set(port as u32, effect, strength);
                }
            }
        }
    }

    pub(super) fn run(&self, cb: Callbacks, ports: Ports, token: u64) {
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
        if self.generation() != token {
            return;
        }
        let start = self.logger.map(|_| std::time::Instant::now());
        let mut work = trace::FieldWork::default();
        let mut staged = None;
        let inputs = input::read(cb, ports, self.analog);
        let mut pcm = [[0i16; 2]; MAX_AUDIO_FRAMES];
        let (frame, picture, change, halt, audio_frames, rumble) = {
            let mut guest = self.guest();
            if self.generation() != token {
                return;
            }
            if !guest.output.ready() {
                return;
            }
            for (port, input) in inputs.into_iter().enumerate() {
                guest
                    .machine
                    .set_controller(port, input.map(|i| i.controller));
                if let Some(input) = input {
                    guest.machine.set_input(port, input.buttons, input.sticks);
                }
            }
            if let Some(trace) = &guest.trace {
                work.cpu.seed_samples(trace.completed_fields());
            }
            let halt = if let Some(mut left) = guest.machine.begin_field() {
                while let Some(lba) = if start.is_some() {
                    guest.machine.run_counted::<true>(&mut left, &mut work.cpu)
                } else {
                    guest.machine.run_budget(&mut left)
                } {
                    // VFS may reenter reset/unload. Only the serialized reader
                    // is borrowed while the host is running its callback.
                    let reader = guest.disks.as_ref().and_then(disks::Disks::reader);
                    let mut sector = [0; 2352];
                    // Never block on a reentrant VFS operation under the guest lock.
                    if let Some(result) = reader.as_ref().and_then(|r| {
                        r.try_lock()
                            .ok()?
                            .try_read_cached_cd_sector(lba, &mut sector)
                    }) {
                        if start.is_some() {
                            work.sector(lba, true, result.is_ok());
                        }
                        let io = &mut guest.machine.bus.io;
                        io.cdrom.supply(&sector, result.ok());
                        io.latch_cdrom_irq();
                        continue;
                    }
                    if !guest.machine.before_disc_io() {
                        break;
                    }
                    drop(guest);
                    let read_start = start.map(|_| std::time::Instant::now());
                    let kind = reader.as_ref().and_then(|r| {
                        r.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .read_cd_sector(lba, &mut sector)
                            .ok()
                    });
                    if let Some(t) = read_start {
                        work.read_us += t.elapsed().as_micros() as u64;
                        work.sector(lba, false, kind.is_some());
                    }
                    drop(reader);
                    guest = self.guest();
                    if self.generation() != token {
                        return;
                    }
                    let io = &mut guest.machine.bus.io;
                    io.cdrom.supply(&sector, kind);
                    io.latch_cdrom_irq();
                }
                guest.machine.halt()
            } else {
                None
            };
            let finished = start.map(|_| std::time::Instant::now());
            let Guest {
                machine,
                output,
                reported,
                rumbled,
                ..
            } = &mut *guest;
            // Told once, even if the frontend has no rumble.
            let mut rumble = [[None; 2]; 2];
            for (port, (changes, told)) in rumble.iter_mut().zip(rumbled).enumerate() {
                let now = machine.rumble(port);
                *changes = input::rumble_changes(*told, now);
                *told = now;
            }
            if let Some(t) = start {
                #[cfg(feature = "gpu-timing")]
                {
                    work.timing_waits = machine.take_timing_waits();
                }
                work.ordered_prepare_ns = machine.take_ordered_prepare_ns();
                work.board_us = t.elapsed().as_micros() as u64;
                if let Some(ns) = machine.triangle_setup_timer() {
                    work.triangle_setup_ns = core::mem::take(ns);
                }
            }
            let (frame, picture) = output.prepare(machine, self.filter);
            if let Some(finished) = finished {
                let now = std::time::Instant::now();
                work.finish_to_stage_ns = now.duration_since(finished).as_nanos() as u64;
                staged = Some(now);
            }
            let change = if picture.field_rate != reported.field_rate {
                Change::AvInfo(av_info(picture, self.filter))
            } else if (picture.width, picture.height) != (reported.width, reported.height) {
                Change::Geometry(geometry(picture, self.filter))
            } else {
                Change::None
            };
            let frames = machine.audio_frames();
            machine.bus.io.drain_audio(&mut pcm[..frames]);
            (frame, picture, change, halt, frames, rumble)
        };
        if let (Some(halt), Some(env)) = (halt, cb.environment)
            && self.generation() == token
        {
            report_halt(env, halt);
        }
        if !matches!(change, Change::None) {
            if self.generation() != token {
                return;
            }
            if let Some(env) = cb.environment {
                match change {
                    Change::None => {}
                    Change::Geometry(mut geometry) => unsafe {
                        env(ENVIRONMENT_SET_GEOMETRY, (&raw mut geometry).cast());
                    },
                    Change::AvInfo(mut info) => unsafe {
                        env(ENVIRONMENT_SET_SYSTEM_AV_INFO, (&raw mut info).cast());
                    },
                }
            }
            // Announced once, even if the frontend refused it. A reset or
            // unload during the call leaves it to the next frame.
            let mut guest = self.guest();
            if self.generation() != token {
                return;
            }
            guest.reported = picture;
        }
        if let Some(set) = self.rumble {
            for (port, changes) in rumble.into_iter().enumerate() {
                for (effect, strength) in changes.into_iter().flatten() {
                    if self.generation() != token {
                        return;
                    }
                    unsafe {
                        set(port as u32, effect, strength);
                    }
                }
            }
        }
        if self.generation() != token {
            return;
        }
        let present_start = start.map(|_| std::time::Instant::now());
        if let (Some(staged), Some(present)) = (staged, present_start) {
            work.stage_to_present_ns = present.duration_since(staged).as_nanos() as u64;
        }
        frame.present(picture, cb.video);
        if let Some(t) = present_start {
            work.present_us = t.elapsed().as_micros() as u64;
        }
        if self.generation() != token {
            return;
        }
        if let Some(batch) = cb.batch {
            unsafe {
                batch(pcm.as_ptr().cast(), audio_frames);
            }
        } else if let Some(sample) = cb.audio {
            for &[left, right] in &pcm[..audio_frames] {
                if self.generation() != token {
                    break;
                }
                unsafe {
                    sample(left, right);
                }
            }
        }
        if let (Some(log), Some(t)) = (self.logger, start) {
            let lines = {
                let mut guest = self.guest();
                if self.generation() != token {
                    return;
                }
                let Guest {
                    machine,
                    output,
                    trace,
                    ..
                } = &mut *guest;
                trace.as_mut().and_then(|window| {
                    window.field(
                        token,
                        t.elapsed(),
                        work,
                        &pcm[..audio_frames],
                        machine,
                        output,
                    )
                })
            };
            if let Some(lines) = lines {
                for line in lines {
                    if self.generation() != token {
                        break;
                    }
                    line.emit(log);
                }
            }
        }
    }
}

pub(super) fn message(env: EnvironmentFn, text: &CStr) {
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
        Halt::Unsupported { pc, access: None } => write!(
            dst,
            "PS1 halted: unsupported instruction or device at guest PC {pc:#010x}."
        ),
        Halt::Unsupported {
            pc,
            access: Some(access),
        } => {
            let access = match access {
                Access::Fetch(addr) => {
                    write!(dst, "PS1 halted: unsupported 4-byte fetch at {addr:#010x}")
                }
                Access::Read { addr, bytes } => write!(
                    dst,
                    "PS1 halted: unsupported {bytes}-byte read at {addr:#010x}"
                ),
                Access::Write { addr, bytes, value } => write!(
                    dst,
                    "PS1 halted: unsupported {bytes}-byte write at {addr:#010x} (value {value:#010x})"
                ),
            };
            access.and_then(|()| write!(dst, ", guest PC {pc:#010x}."))
        }
    };
    if written.is_ok()
        && let Ok(text) = CStr::from_bytes_until_nul(&bytes)
    {
        message(env, text);
    }
}

fn memory_map(env: EnvironmentFn, session: Option<&Session>) {
    let descriptors = session.map(|s| {
        let mut guest = s.guest();
        let main = RetroMemoryDescriptor {
            flags: MEMDESC_SYSTEM_RAM,
            ptr: guest.machine.ram_ptr().cast(),
            offset: 0,
            start: 0,
            select: 0,
            disconnect: 0,
            len: RAM_SIZE,
            addrspace: ptr::null(),
        };
        let scratch = RetroMemoryDescriptor {
            ptr: guest.machine.bus.scratch_ptr().cast(),
            start: crate::ps1::SCRATCH_BASE as usize,
            len: crate::ps1::SCRATCH_SIZE,
            ..main
        };
        [main, scratch]
    });
    let mut map = RetroMemoryMap {
        descriptors: descriptors.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
        num_descriptors: descriptors.as_ref().map_or(0, |d| d.len() as u32),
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
    if let Some(session) = &session {
        session.stop_rumble();
    }
    drop(session);
}

pub(super) fn probing(epoch: u64) -> bool {
    let rt = runtime();
    rt.epoch == epoch && rt.phase == Phase::Probing
}

enum Candidate {
    Machine(Arc<Session>),
    Refused(String),
    Ps2,
}

pub(super) fn load(path: Option<&CStr>) -> bool {
    if path.is_some_and(|p| p.is_empty() || p.to_bytes().len() > 16 * 1024) {
        return false;
    }
    let (vfs, env, epoch) = {
        let mut rt = runtime();
        let (Phase::Ready, Some(env)) = (rt.phase, rt.callbacks.environment) else {
            return false;
        };
        if path.is_none() && (!rt.no_game_accepted || rt.callbacks.video.is_none()) {
            return false;
        }
        rt.phase = Phase::Probing;
        (rt.vfs, env, rt.epoch)
    };
    let analog = input::analog_option(env);
    let rumble = input::rumble_interface(env);
    let result = std::panic::catch_unwind(|| {
        let analog = match analog {
            Ok(analog) => analog,
            Err(reason) => return Some(Candidate::Refused(reason.into())),
        };
        let policy = match path.map(|_| disks::policy(env)).transpose() {
            Ok(policy) => policy.unwrap_or(DiscPolicy::Strict),
            Err(reason) => return Some(Candidate::Refused(reason.into())),
        };
        let playlist = match path {
            Some(path) if path.to_bytes().last_chunk::<4>().is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".m3u")) =>
                Some(obelisk_media::read_playlist(&vfs?, path).ok()?),
            _ => None,
        };
        let path = playlist.as_ref().map(|list| list[0].as_c_str()).or(path);
        let mut mounted = None;
        let machine = match path {
            Some(path) => match policy.open(&vfs?, path).ok()? {
                Content::PsxExe(mut file) if playlist.is_none() => Machine::load(&mut file).ok()?,
                Content::PsxExe(_) => return None,
                Content::Disc(mut disc) => {
                    let record = policy.boot_record(&mut disc).ok()?;
                    if record.console == Console::Ps2 {
                        return Some(Candidate::Ps2);
                    }
                    if !probing(epoch) {
                        return None;
                    }
                    let Ok(dir) = super::firmware::system_directory(env) else {
                        const MESSAGE: &str = "PS1 disc identified; a frontend system directory with compatible firmware is required.";
                        return Some(Candidate::Refused(MESSAGE.into()));
                    };
                    let region = disks::territory(&mut disc, record.region)?;
                    let firmware = match super::firmware::lookup(env, vfs, epoch, Some((&dir, region))) {
                        Ok(firmware) if probing(epoch) => firmware,
                        Ok(_) => return None,
                        Err(reason) => return Some(Candidate::Refused(reason)),
                    };
                    let mut machine = Machine::boot(firmware).ok()?;
                    machine.bus.io.cdrom.mount(disc.toc().clone(), region);
                    let identity = disks::fingerprint(&mut disc, &record)?;
                    let mut disks = disks::Disks::new(path.to_owned(), disc, policy, identity);
                    if let Some(list) = playlist.as_ref() {
                        disks.append_images(vfs?, &list[1..], machine.firmware_region())?;
                    }
                    mounted = Some(disks);
                    machine
                }
            },
            None => match super::firmware::lookup(env, vfs, epoch, None) {
                Ok(image) if probing(epoch) => Machine::boot(image).ok()?,
                Ok(_) => return None,
                Err(reason) => return Some(Candidate::Refused(reason)),
            },
        };
        if !probing(epoch) || runtime().callbacks.video.is_none() {
            return None;
        }
        let filter = match Filter::read(env) {
            Ok(value) => value,
            Err(reason) => return Some(Candidate::Refused(reason.into())),
        };
        let logger = trace::logger(env);
        if !probing(epoch) {
            return None;
        }
        let output = Output::negotiate(env, logger.is_some())?;
        let session = Session::new(machine, analog, rumble, output, filter, mounted, logger);
        Some(Candidate::Machine(session))
    })
    .ok()
    .flatten();
    if !probing(epoch) {
        return false;
    }
    match result {
        Some(Candidate::Machine(session)) => {
            {
                let mut rt = runtime();
                if rt.epoch != epoch || rt.phase != Phase::Probing {
                    return false;
                }
                rt.ps1 = Some(Arc::clone(&session));
                rt.phase = Phase::Loaded;
            }
            if session.guest().disks.is_some() {
                disks::register(env);
                if !runtime()
                    .ps1
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &session))
                {
                    return false;
                }
            }
            memory_map(env, Some(&session));
            let rt = runtime();
            return rt.phase == Phase::Loaded
                && rt.ps1.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session));
        }
        Some(Candidate::Refused(reason)) => {
            message(
                env,
                &std::ffi::CString::new(reason).expect("NUL-free firmware message"),
            );
        }
        Some(Candidate::Ps2) => message(env, crate::ps2::DISC_STATUS),
        None => {}
    }
    let mut rt = runtime();
    if rt.epoch == epoch && rt.phase == Phase::Probing {
        rt.phase = Phase::Ready;
    }
    false
}
