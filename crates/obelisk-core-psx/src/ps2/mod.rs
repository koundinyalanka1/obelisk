//! PS2 board interfaces. The R3000 IOP's PS1-compatible peripherals use the
//! same registers and device state as the PS1 board.
use core::ffi::CStr;

pub use crate::devices::cdrom::Tray;
pub use crate::devices::iop::IopDevices as Ps1ModeIo;

pub(crate) const DISC_STATUS: &CStr = c"PS2 disc identified; PS2 emulation is not implemented.";
