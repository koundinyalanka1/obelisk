mod machine;
use crate::ps2;
pub(crate) use machine::GuestMachine;
pub(super) mod disks;
pub(super) mod state;
pub(super) mod trace;
use super::{Callbacks, Phase, Ports, input, runtime};
use crate::playstation_video::{Filter, Output};
use crate::ps1::{AUDIO_HZ, Access, Halt, MAX_HEIGHT, Machine, Picture, RAM_SIZE, Region, Rumble};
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

#[derive(Clone, Copy)]
pub(crate) enum DiscRequest {
    Cd2352(u32),
    User2048(u32),
}

impl DiscRequest {
    pub(crate) fn read(
        self,
        reader: &mut Disc<impl obelisk_media::ReadAt>,
        sector: &mut obelisk_media::CdSector,
    ) -> obelisk_media::MediaResult<obelisk_media::SectorFormat> {
        match self {
            Self::Cd2352(lba) => reader.read_cd_sector(lba, sector),
            Self::User2048(lba) => {
                reader.stream_user_sector(lba, sector.first_chunk_mut().unwrap())?;
                Ok(obelisk_media::SectorFormat::Cooked)
            }
        }
    }
}

struct Guest {
    trace: Option<Box<trace::Window>>,
    machine: GuestMachine,
    disks: Option<disks::Disks>,
    output: Output,
    /// The picture size and rate the frontend last heard of.
    reported: Picture,
    /// The motors the frontend last heard of, per port.
    rumbled: [Rumble; 8],
}

impl Guest {
    fn restart_trace(&mut self) {
        if let Some(trace) = &mut self.trace {
            trace.restart();
            if let GuestMachine::Ps1(m) = &mut self.machine {
                *m.triangle_setup_timer() = Some(0)
            }
            self.output.take_stats();
        }
    }
}

fn av_info(picture: Picture, filter: Filter, ps2: bool) -> RetroSystemAvInfo {
    RetroSystemAvInfo {
        geometry: geometry(picture, filter, ps2),
        timing: RetroSystemTiming {
            fps: picture.field_rate,
            sample_rate: if ps2 { ps2::AUDIO_HZ } else { AUDIO_HZ }.into(),
        },
    }
}

/// Every mode keeps the 4:3 picture of a television.
fn geometry(picture: Picture, filter: Filter, ps2: bool) -> RetroGameGeometry {
    RetroGameGeometry {
        base_width: picture.width as u32,
        base_height: picture.height as u32,
        max_width: if ps2 { 1280 } else { filter.max_width() },
        max_height: if ps2 { 1024 } else { MAX_HEIGHT as u32 },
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
    ps2: bool,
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
        machine: impl Into<GuestMachine>,
        analog: bool,
        rumble: Option<SetRumbleState>,
        output: Output,
        filter: Filter,
        disks: Option<disks::Disks>,
        logger: Option<obelisk_abi::raw::LogPrintf>,
    ) -> Arc<Self> {
        let mut machine = machine.into();
        let ps2 = matches!(machine, GuestMachine::Ps2(_));
        if let GuestMachine::Ps1(m) = &mut machine {
            output.attach(m);
            *m.triangle_setup_timer() = logger.map(|_| 0);
        } else if let GuestMachine::Ps2(m) = &mut machine {
            output.attach_ps2(m);
        }
        Arc::new(Self {
            logger,
            filter,
            ps2,
            analog,
            rumble,
            guest: Mutex::new(Guest {
                trace: logger.map(|_| Box::default()),
                disks,
                reported: machine.picture(),
                machine,
                output,
                rumbled: [Rumble::default(); 8],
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
    pub(super) fn region(&self) -> u32 {
        let guest = self.guest();
        let pal = match &guest.machine {
            GuestMachine::Ps1(m) => m.firmware_region() == Some(Region::Europe),
            GuestMachine::Ps2(m) => m.picture().field_rate == 50.,
        };
        if pal {
            obelisk_abi::raw::REGION_PAL
        } else {
            obelisk_abi::raw::REGION_NTSC
        }
    }
    pub(super) fn av_info(&self) -> RetroSystemAvInfo {
        av_info(self.guest().reported, self.filter, self.ps2)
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
        let mut unsupported_drive_command = None;
        let count = if self.ps2 { 8 } else { 2 };
        let inputs = input::read(cb, ports, self.analog, count);
        let mut pcm = [[0i16; 2]; 1024];
        let (frame, picture, change, halt, audio_frames, rumble) = {
            let mut guest = self.guest();
            if self.generation() != token {
                return;
            }
            if !guest.output.ready() {
                return;
            }
            for (port, input) in inputs.into_iter().take(count).enumerate() {
                guest.machine.input(port, input);
            }
            if let Some(trace) = &guest.trace {
                work.cpu.seed_samples(trace.completed_fields());
            }
            let halt = if let Some(mut left) = guest.machine.begin_field() {
                while let Some(request) = guest
                    .machine
                    .run(&mut left, start.is_some().then_some(&mut work.cpu))
                {
                    let (lba, raw) = match request {
                        DiscRequest::Cd2352(n) => (n, true),
                        DiscRequest::User2048(n) => (n, false),
                    };
                    // VFS may reenter reset/unload. Only the serialized reader
                    // is borrowed while the host is running its callback.
                    let reader = guest.disks.as_ref().and_then(disks::Disks::reader);
                    let mut sector = [0; 2352];
                    // Never block on a reentrant VFS operation under the guest lock.
                    if raw
                        && let Some(result) = reader.as_ref().and_then(|r| {
                            r.try_lock()
                                .ok()?
                                .try_read_cached_cd_sector(lba, &mut sector)
                        })
                    {
                        if start.is_some() {
                            work.sector(lba, true, result.is_ok());
                        }
                        guest.machine.supply(request, &sector, result.ok());
                        continue;
                    }
                    if !guest.machine.before_disc_io() {
                        break;
                    }
                    drop(guest);
                    let read_start = start.map(|_| std::time::Instant::now());
                    let kind = reader.as_ref().and_then(|r| {
                        let mut reader = r.lock().unwrap_or_else(PoisonError::into_inner);
                        request.read(&mut reader, &mut sector).ok()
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
                    guest.machine.supply(request, &sector, kind);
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
            let mut rumble = [[None; 2]; 8];
            for (port, (changes, told)) in rumble.iter_mut().zip(rumbled).take(count).enumerate() {
                let now = machine.rumble(port);
                *changes = input::rumble_changes(*told, now);
                *told = now;
            }
            if let Some(t) = start {
                work.board_us = t.elapsed().as_micros() as u64;
            }
            if start.is_some()
                && let GuestMachine::Ps1(machine) = &mut *machine
            {
                #[cfg(feature = "gpu-timing")]
                {
                    work.timing_waits = machine.take_timing_waits();
                }
                work.ordered_prepare_ns = machine.take_ordered_prepare_ns();

                if let Some(ns) = machine.triangle_setup_timer() {
                    work.triangle_setup_ns = core::mem::take(ns);
                }
            }
            let (frame, picture) = match machine {
                GuestMachine::Ps1(m) => output.prepare(m, self.filter),
                GuestMachine::Ps2(m) => {
                    unsupported_drive_command = m.take_unsupported_drive_command();
                    output.prepare_ps2(m, self.filter)
                }
            };
            if let Some(finished) = finished {
                let now = std::time::Instant::now();
                work.finish_to_stage_ns = now.duration_since(finished).as_nanos() as u64;
                staged = Some(now);
            }
            let change = if picture.field_rate != reported.field_rate {
                Change::AvInfo(av_info(picture, self.filter, self.ps2))
            } else if (picture.width, picture.height) != (reported.width, reported.height) {
                Change::Geometry(geometry(picture, self.filter, self.ps2))
            } else {
                Change::None
            };
            let frames = machine.drain_audio(&mut pcm);
            (frame, picture, change, halt, frames, rumble)
        };
        // A frontend may call reset or unload while handling a message.
        // Dispatch only after releasing the guest lock.
        if let (Some(command), Some(env)) = (unsupported_drive_command, cb.environment)
            && self.generation() == token
        {
            let text = std::ffi::CString::new(format!(
                "Obelisk can't handle PS2 drive command {command:#04x}. This disc may not start."
            ))
            .expect("drive command message contains no NUL");
            message(env, &text);
        }
        if let (Some(halt), Some(env)) = (halt, cb.environment)
            && self.generation() == token
        {
            report_halt(env, halt, self.ps2);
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
                trace.as_mut().and_then(|window| match machine {
                    GuestMachine::Ps1(m) => {
                        window.field(token, t.elapsed(), work, &pcm[..audio_frames], m, output)
                    }
                    GuestMachine::Ps2(m) => window.ps2(m, work, audio_frames),
                })
            };
            if let Some(lines) = lines {
                for line in lines {
                    if self.generation() != token {
                        break;
                    }
                    line.emit(log, self.ps2);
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

fn report_halt(env: EnvironmentFn, halt: Halt, ps2: bool) {
    let mut bytes = [0u8; 128];
    let mut dst = &mut bytes[..127];
    let written = match halt {
        Halt::Exception { pc, code } => {
            write!(
                dst,
                "PS{} halted: exception {code} at guest PC {pc:#010x}.",
                if ps2 { 2 } else { 1 }
            )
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
            len: s.memory_size(obelisk_abi::raw::MEMORY_SYSTEM_RAM),
            addrspace: ptr::null(),
        };
        let scratch = RetroMemoryDescriptor {
            ptr: guest.machine.scratch_ptr().cast(),
            start: if s.ps2 {
                0x70000000
            } else {
                crate::ps1::SCRATCH_BASE as usize
            },
            len: if s.ps2 {
                ps2::SCRATCH_SIZE
            } else {
                crate::ps1::SCRATCH_SIZE
            },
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
    let result = std::panic::catch_unwind(|| candidate(path, vfs, env, epoch))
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
                rt.session = Some(Arc::clone(&session));
                rt.phase = Phase::Loaded;
            }
            if session.guest().disks.is_some() {
                disks::register(env);
                if !runtime()
                    .session
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &session))
                {
                    return false;
                }
            }
            memory_map(env, Some(&session));
            let rt = runtime();
            return rt.phase == Phase::Loaded
                && rt
                    .session
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
        }
        Some(Candidate::Refused(reason)) => {
            message(
                env,
                &std::ffi::CString::new(reason).expect("NUL-free firmware message"),
            );
        }
        None => {}
    }
    let mut rt = runtime();
    if rt.epoch == epoch && rt.phase == Phase::Probing {
        rt.phase = Phase::Ready;
    }
    false
}

fn candidate(
    path: Option<&CStr>,
    vfs: Option<crate::vfs::FrontendVfs>,
    env: EnvironmentFn,
    epoch: u64,
) -> Option<Candidate> {
    let analog = input::analog_option(env);
    let rumble = input::rumble_interface(env);
    let analog = match analog {
        Ok(analog) => analog,
        Err(reason) => return Some(Candidate::Refused(reason.into())),
    };
    let policy = match path.map(|_| disks::policy(env)).transpose() {
        Ok(policy) => policy.unwrap_or(DiscPolicy::Strict),
        Err(reason) => return Some(Candidate::Refused(reason.into())),
    };
    let playlist = match path {
        Some(path)
            if path
                .to_bytes()
                .last_chunk::<4>()
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".m3u")) =>
        {
            Some(obelisk_media::read_playlist(&vfs?, path).ok()?)
        }
        _ => None,
    };
    let path = playlist.as_ref().map(|list| list[0].as_c_str()).or(path);
    let mut mounted = None;
    let mut machine: GuestMachine = match path {
        Some(path) => match policy.open(&vfs?, path).ok()? {
            Content::PsxExe(mut file) if playlist.is_none() => {
                Machine::load(&mut file).ok()?.into()
            }
            Content::Ps2Elf(image) if playlist.is_none() => {
                GuestMachine::Ps2(ps2::Machine::load_elf(image)?)
            }
            Content::PsxExe(_) | Content::Ps2Elf(_) => return None,
            Content::Disc(mut disc) => {
                let record = policy.boot_record(&mut disc).ok()?;
                if !probing(epoch) {
                    return None;
                }
                let (machine, region) = if record.console == Console::Ps2 {
                    let fw = match ps2::firmware::lookup(env, vfs?, epoch, Some(&record)) {
                        Ok(fw) if probing(epoch) => fw,
                        Ok(_) => return None,
                        Err(reason) => return Some(Candidate::Refused(reason)),
                    };
                    let region = fw.discs;
                    (
                        GuestMachine::Ps2(ps2::Machine::boot(
                            fw,
                            ps2::Medium::for_disc(&disc, record.serial),
                        )?),
                        region,
                    )
                } else {
                    let Ok(dir) = super::firmware::system_directory(env) else {
                        const MESSAGE: &str = "PS1 disc identified; a frontend system directory with compatible firmware is required.";
                        return Some(Candidate::Refused(MESSAGE.into()));
                    };
                    let region = disks::territory(&mut disc, record.region)?;
                    let firmware =
                        match super::firmware::lookup(env, vfs, epoch, Some((&dir, region))) {
                            Ok(firmware) if probing(epoch) => firmware,
                            Ok(_) => return None,
                            Err(reason) => return Some(Candidate::Refused(reason)),
                        };
                    let mut machine = Machine::boot(firmware).ok()?;
                    machine.bus.io.cdrom.mount(disc.toc().clone(), region);
                    let region = machine
                        .firmware_region()
                        .map_or(disks::DiscRegion::Any, disks::DiscRegion::Require);
                    (machine.into(), region)
                };
                let identity = disks::fingerprint(&mut disc, &record)?;
                let mut disks = disks::Disks::new(
                    record.console,
                    region,
                    path.to_owned(),
                    disc,
                    policy,
                    identity,
                );
                if let Some(list) = playlist.as_ref() {
                    disks.append_images(vfs?, &list[1..])?;
                }
                mounted = Some(disks);
                machine
            }
        },
        None => match super::firmware::option(env, c"obelisk_no_game")
            .as_deref()
            .map(CStr::to_bytes)
        {
            None | Some(b"ps1") => match super::firmware::lookup(env, vfs, epoch, None) {
                Ok(image) if probing(epoch) => Machine::boot(image).ok()?.into(),
                Ok(_) => return None,
                Err(reason) => return Some(Candidate::Refused(reason)),
            },
            Some(b"ps2") => match ps2::firmware::lookup(env, vfs?, epoch, None) {
                Ok(fw) if probing(epoch) => {
                    GuestMachine::Ps2(ps2::Machine::boot(fw, ps2::Medium::EMPTY)?)
                }
                Ok(_) => return None,
                Err(reason) => return Some(Candidate::Refused(reason)),
            },
            _ => return Some(Candidate::Refused("Invalid obelisk_no_game value.".into())),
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
    let output = if let GuestMachine::Ps2(board) = &mut machine {
        board.bob = match super::firmware::option(env, c"obelisk_ps2_deinterlace")
            .as_deref()
            .map(CStr::to_bytes)
        {
            None | Some(b"auto" | b"weave") => false,
            Some(b"bob") => true,
            _ => {
                return Some(Candidate::Refused(
                    "Invalid obelisk_ps2_deinterlace value.".into(),
                ));
            }
        };
        if !probing(epoch) {
            return None;
        }
        Output::negotiate(env, logger.is_some(), true)
            .or_else(|| probing(epoch).then(|| Output::ps2(env)).flatten())?
    } else {
        Output::negotiate(env, logger.is_some(), false)?
    };
    let session = Session::new(machine, analog, rumble, output, filter, mounted, logger);
    Some(Candidate::Machine(session))
}
