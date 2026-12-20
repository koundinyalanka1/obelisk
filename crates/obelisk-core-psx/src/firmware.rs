//! Firmware-only loads use the frontend's system directory and its VFS.
use super::{FrontendVfs, playstation::probing};
use crate::ps1::{Firmware, FirmwareError, Kind};
use core::ffi::{CStr, c_char};
use core::ptr;
use obelisk_abi::raw::{
    ENVIRONMENT_GET_SYSTEM_DIRECTORY, EnvironmentFn, GET_VARIABLE, SET_VARIABLES, Variable,
};
use obelisk_media::Source;
use std::ffi::CString;
use std::fmt::Write;

const OPTION: &CStr = c"obelisk_ps1_bios";
const SLOTS: [&str; 4] = [
    "scph5501.bin",
    "scph5500.bin",
    "scph5502.bin",
    "openbios.bin",
];

pub(super) fn register_options(env: EnvironmentFn) {
    let mut options = [
        Variable {
            key: OPTION.as_ptr(),
            value: c"PS1 firmware (reload); auto|sony|openbios".as_ptr(),
        },
        Variable {
            key: super::input::OPTION.as_ptr(),
            value: c"DualShock mode at power-on (reload); digital|analog".as_ptr(),
        },
        Variable {
            key: super::playstation::disks::POLICY_OPTION.as_ptr(),
            value: c"Allow incomplete PS1 discs (reload); disabled|enabled".as_ptr(),
        },
        Variable {
            key: super::playstation_video::FILTER_OPTION.as_ptr(),
            value: c"Display filter (reload); native|pixel|smooth|sharp|enhanced".as_ptr(),
        },
        Variable {
            key: super::playstation::trace::OPTION.as_ptr(),
            value: c"Playtest diagnostics (reload); disabled|enabled".as_ptr(),
        },
        Variable {
            key: c"obelisk_no_game".as_ptr(),
            value: c"Console for no-content launch (reload); ps1|ps2".as_ptr(),
        },
        Variable {
            key: c"obelisk_ps2_bios".as_ptr(),
            value: c"PS2 firmware region (reload); auto|strict_region|any_region".as_ptr(),
        },
        Variable {
            key: c"obelisk_ps2_deinterlace".as_ptr(),
            value: c"PS2 interlaced video (reload); auto|weave|bob".as_ptr(),
        },
        #[cfg(feature = "diagnostic")]
        Variable {
            key: super::hardware::OPTION.as_ptr(),
            value: c"Diagnostic Vulkan feedback (reload); auto|local|subpass|copy".as_ptr(),
        },
        Variable {
            key: ptr::null(),
            value: ptr::null(),
        },
    ];
    unsafe { env(SET_VARIABLES, options.as_mut_ptr().cast()) };
}

#[derive(PartialEq)]
enum Choice {
    Auto,
    Sony,
    OpenBios,
}

pub(crate) fn option(env: EnvironmentFn, key: &CStr) -> Option<CString> {
    let mut v = Variable {
        key: key.as_ptr(),
        value: std::ptr::null(),
    };
    if !unsafe { env(GET_VARIABLE, (&raw mut v).cast()) } || v.value.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(v.value) }.to_owned())
}
fn choice(env: EnvironmentFn) -> Result<Choice, &'static str> {
    let Some(choice) = option(env, OPTION) else {
        return Ok(Choice::Auto);
    };
    match choice.to_bytes() {
        b"auto" => Ok(Choice::Auto),
        b"sony" => Ok(Choice::Sony),
        b"openbios" => Ok(Choice::OpenBios),
        _ => Err("Invalid obelisk_ps1_bios value."),
    }
}

pub(super) fn system_directory(env: EnvironmentFn) -> Result<Vec<u8>, &'static str> {
    let mut path: *const c_char = ptr::null();
    if !unsafe { env(ENVIRONMENT_GET_SYSTEM_DIRECTORY, (&raw mut path).cast()) } || path.is_null() {
        return Err("PS1 firmware needs a frontend system directory.");
    }
    let dir = unsafe { CStr::from_ptr(path) }.to_bytes();
    if dir.is_empty() || dir.len() > 16 * 1024 {
        return Err("Invalid frontend system directory for PS1 firmware.");
    }
    let mut prefix = dir.to_vec();
    if !dir.ends_with(b"/") && !dir.ends_with(b"\\") {
        prefix.push(if dir.contains(&b'\\') && !dir.contains(&b'/') {
            b'\\'
        } else {
            b'/'
        });
    }
    Ok(prefix)
}

fn read_slot(vfs: FrontendVfs, dir: &[u8], name: &str) -> Result<Firmware, &'static str> {
    let path = CString::new([dir, name.as_bytes()].concat()).expect("NUL-free VFS path");
    let mut file = vfs.open(&path).map_err(|_| "missing or inaccessible")?;
    Firmware::read(&mut file).map_err(|err| match err {
        FirmwareError::Size => "wrong size",
        FirmwareError::Media(_) => "read failed",
        FirmwareError::Allocation => "out of memory",
    })
}

pub(super) fn lookup(
    env: EnvironmentFn,
    vfs: Option<FrontendVfs>,
    epoch: u64,
    disc: Option<(&[u8], Option<obelisk_media::Region>)>,
) -> Result<Firmware, String> {
    let vfs = vfs.ok_or("PS1 firmware needs the frontend read-only VFS.")?;
    let choice = choice(env)?;
    if !probing(epoch) {
        return Err("Load cancelled.".into());
    }
    let owned;
    let dir = match disc {
        Some((dir, _)) => dir,
        None => {
            owned = system_directory(env)?;
            &owned
        }
    };
    let mut reasons = String::from("PS1 firmware unavailable.");
    let mut fallback = None;
    // An explicit OpenBIOS selection tries its conventional slot first.
    let slots = if choice == Choice::OpenBios {
        [SLOTS[3], SLOTS[0], SLOTS[1], SLOTS[2]]
    } else {
        SLOTS
    };
    for slot in slots {
        if !probing(epoch) {
            return Err("Load cancelled.".into());
        }
        let reason = match read_slot(vfs, dir, slot) {
            Err(reason) => reason,
            Ok(image) => match (image.known().map(|id| id.kind), &choice) {
                (None, _) => "unknown SHA-1",
                (Some(Kind::Sony(region)), _) if disc.is_some_and(|(_, r)| r != Some(region)) => {
                    "disc region mismatch"
                }
                (Some(Kind::Sony(_)), Choice::Auto | Choice::Sony)
                | (Some(Kind::OpenBios), Choice::OpenBios) => return Ok(image),
                (Some(Kind::OpenBios), Choice::Auto) => {
                    fallback.get_or_insert(image);
                    continue;
                }
                _ => "wrong firmware type",
            },
        };
        write!(reasons, " {slot}: {reason}.").expect("write to String");
    }
    fallback.ok_or(reasons)
}
