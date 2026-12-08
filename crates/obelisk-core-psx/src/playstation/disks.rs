//! Standard Libretro tray and playlist callbacks. Only the active disc keeps
//! a VFS reader. All host I/O and handle closure take place outside the guest lock.
use super::*;
use crate::vfs::FrontendVfs;
use obelisk_abi::raw::{
    ENVIRONMENT_SET_DISK_CONTROL_INTERFACE, GET_VARIABLE, RetroDiskControlCallback, RetroGameInfo,
    Variable,
};
use std::ffi::CString;

pub(crate) const POLICY_OPTION: &CStr = c"obelisk_ps1_incomplete_disc";

pub(super) fn policy(env: EnvironmentFn) -> Result<DiscPolicy, &'static str> {
    let mut var = Variable {
        key: POLICY_OPTION.as_ptr(),
        value: ptr::null(),
    };
    if !unsafe { env(GET_VARIABLE, (&raw mut var).cast()) } || var.value.is_null() {
        return Ok(DiscPolicy::Strict);
    }
    match unsafe { CStr::from_ptr(var.value) }.to_bytes() {
        b"disabled" => Ok(DiscPolicy::Strict),
        b"enabled" => Ok(DiscPolicy::AllowIncompletePs1),
        _ => Err("Invalid obelisk_ps1_incomplete_disc value."),
    }
}

pub(crate) struct Disks {
    policy: DiscPolicy,
    paths: Vec<Option<CString>>,
    index: Option<usize>,
    ejected: bool,
    reader: Option<Arc<Mutex<Disc<File>>>>,
}

impl Disks {
    pub(super) fn new(path: CString, disc: Disc<File>, policy: DiscPolicy) -> Self {
        Self {
            policy,
            paths: vec![Some(path)],
            index: Some(0),
            ejected: false,
            reader: Some(Arc::new(Mutex::new(disc))),
        }
    }

    pub(super) fn reader(&self) -> Option<Arc<Mutex<Disc<File>>>> {
        self.reader.clone()
    }
}

pub(super) fn territory(
    disc: &mut Disc<File>,
    boot_region: Option<Region>,
) -> Option<Option<Region>> {
    // Two BCD digits for minutes, including the 150-sector lead-in.
    if disc.toc().leadout() >= 100 * 60 * 75 - 150 {
        return None;
    }
    let mut license = [0; 2048];
    disc.read_user_sector(4, &mut license).ok()?;
    Some(Region::from_license(&license).or(boot_region))
}

fn verify(
    vfs: FrontendVfs,
    path: &CStr,
    bios: Option<Region>,
    policy: DiscPolicy,
) -> Option<(Disc<File>, Option<Region>)> {
    let Content::Disc(mut disc) = policy.open(&vfs, path).ok()? else {
        return None;
    };
    let (console, boot_region) = policy.identify_boot(&mut disc).ok()?;
    if console != Console::Ps1 {
        return None;
    }
    let region = territory(&mut disc, boot_region)?;
    if bios.is_some() && bios != region {
        return None;
    }
    Some((disc, region))
}

fn session() -> Option<Arc<Session>> {
    runtime().ps1.clone()
}

extern "C" fn ejected() -> bool {
    session().is_some_and(|s| s.guest().disks.as_ref().is_some_and(|d| d.ejected))
}
extern "C" fn count() -> u32 {
    session()
        .and_then(|s| s.guest().disks.as_ref().map(|d| d.paths.len() as u32))
        .unwrap_or(0)
}
extern "C" fn index() -> u32 {
    session()
        .and_then(|s| {
            s.guest()
                .disks
                .as_ref()
                .map(|d| d.index.unwrap_or(d.paths.len()) as u32)
        })
        .unwrap_or(0)
}

extern "C" fn select(index: u32) -> bool {
    let Some(s) = session() else { return false };
    let mut guest = s.guest();
    let Some(d) = &mut guest.disks else {
        return false;
    };
    if !d.ejected {
        return false;
    }
    let index = index as usize;
    if d.paths.get(index).is_some_and(Option::is_none) {
        return false;
    }
    d.index = (index < d.paths.len()).then_some(index);
    s.cancel_frame();
    true
}

extern "C" fn add() -> bool {
    let Some(s) = session() else { return false };
    let mut guest = s.guest();
    let Some(d) = &mut guest.disks else {
        return false;
    };
    if d.paths.len() == u32::MAX as usize || d.paths.try_reserve(1).is_err() {
        return false;
    }
    d.paths.push(None);
    s.cancel_frame();
    true
}

unsafe extern "C" fn replace(index: u32, info: *const RetroGameInfo) -> bool {
    let (s, vfs) = {
        let rt = runtime();
        (rt.ps1.clone(), rt.vfs)
    };
    let (Some(s), Some(vfs)) = (s, vfs) else {
        return false;
    };
    let index = index as usize;
    let (token, bios, policy) = {
        let guest = s.guest();
        let Some(d) = &guest.disks else { return false };
        if !d.ejected || index >= d.paths.len() {
            return false;
        }
        (s.generation(), guest.machine.firmware_region(), d.policy)
    };
    let replacement = if let Some(info) = unsafe { info.as_ref() } {
        if info.path.is_null() {
            return false;
        }
        let path = unsafe { CStr::from_ptr(info.path) };
        if path.is_empty()
            || path.to_bytes().len() > 16 * 1024
            || verify(vfs, path, bios, policy).is_none()
        {
            return false;
        }
        Some(path.to_owned())
    } else {
        None
    };
    let mut guest = s.guest();
    if s.generation() != token {
        return false;
    }
    let d = guest.disks.as_mut().expect("disc session");
    if let Some(path) = replacement {
        d.paths[index] = Some(path)
    } else {
        d.paths.remove(index);
        d.index = d.index.and_then(|i| match i.cmp(&index) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(i - 1),
            std::cmp::Ordering::Less => Some(i),
        });
    }
    s.cancel_frame();
    true
}

extern "C" fn set_ejected(open: bool) -> bool {
    let (s, vfs) = {
        let rt = runtime();
        (rt.ps1.clone(), rt.vfs)
    };
    let (Some(s), Some(vfs)) = (s, vfs) else {
        return false;
    };
    let mut guest = s.guest();
    let Some(d) = guest.disks.as_mut() else {
        return false;
    };
    if d.ejected == open {
        return true;
    }
    if open {
        d.ejected = true;
        let old = d.reader.take();
        let io = &mut guest.machine.bus.io;
        io.cdrom.eject();
        io.latch_cdrom_irq();
        s.cancel_frame();
        drop(guest);
        drop(old);
        return true;
    }
    let policy = d.policy;
    let path = d.index.and_then(|i| d.paths[i].clone());
    let token = s.generation();
    let bios = guest.machine.firmware_region();
    drop(guest);
    let image = if let Some(path) = path {
        let Some(image) = verify(vfs, &path, bios, policy) else {
            return false;
        };
        Some(image)
    } else {
        None
    };
    let mut guest = s.guest();
    if s.generation() != token {
        return false;
    }
    let tray = image
        .as_ref()
        .map(|(disc, region)| (disc.toc().clone(), *region));
    guest.machine.bus.io.cdrom.close(tray);
    let d = guest.disks.as_mut().expect("disc session");
    d.reader = image.map(|(disc, _)| Arc::new(Mutex::new(disc)));
    d.ejected = false;
    s.cancel_frame();
    true
}

pub(super) fn register(env: EnvironmentFn) {
    let mut callbacks = RetroDiskControlCallback {
        set_eject_state: set_ejected,
        get_eject_state: ejected,
        get_image_index: index,
        set_image_index: select,
        get_num_images: count,
        replace_image_index: replace,
        add_image_index: add,
    };
    unsafe {
        env(
            ENVIRONMENT_SET_DISK_CONTROL_INTERFACE,
            (&raw mut callbacks).cast(),
        );
    }
}
