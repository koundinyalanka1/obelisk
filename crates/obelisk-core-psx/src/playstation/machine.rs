//! Session-facing machine operations. Device registers and timing stay
//! on their respective boards. Host callbacks stay in the session.
use super::*;
use crate::{ps1, ps2};
use emu_common::state::{State, Stream};
use obelisk_media::SectorFormat;

pub(crate) enum GuestMachine {
    Ps1(Box<Machine>),
    Ps2(Box<ps2::Machine>),
}
impl From<Machine> for GuestMachine {
    fn from(m: Machine) -> Self {
        Self::Ps1(Box::new(m))
    }
}
impl State for GuestMachine {
    fn state(&mut self, s: &mut Stream<'_>) -> emu_common::state::Result {
        match self {
            Self::Ps1(m) => m.state(s),
            Self::Ps2(m) => m.state(s),
        }
    }
}
impl GuestMachine {
    pub fn identity(&self) -> [u8; 20] {
        match self {
            Self::Ps1(m) => m.identity,
            Self::Ps2(m) => m.identity,
        }
    }
    pub fn picture(&self) -> Picture {
        match self {
            Self::Ps1(m) => m.picture(),
            Self::Ps2(m) => m.picture(),
        }
    }
    pub fn ram_ptr(&mut self) -> *mut u8 {
        match self {
            Self::Ps1(m) => m.ram_ptr(),
            Self::Ps2(m) => m.ram_ptr(),
        }
    }
    pub fn card_ptr(&mut self) -> *mut u8 {
        match self {
            Self::Ps1(m) => m.card_ptr(),
            Self::Ps2(m) => m.card_ptr(),
        }
    }
    pub fn scratch_ptr(&mut self) -> *mut u8 {
        match self {
            Self::Ps1(m) => m.bus.scratch_ptr(),
            Self::Ps2(m) => m.scratch_ptr(),
        }
    }
    pub fn reset(&mut self) {
        match self {
            Self::Ps1(m) => m.reset(),
            Self::Ps2(m) => m.reset(),
        }
    }
    #[cfg(not(target_os = "ios"))]
    pub fn checkpoint_vram(&mut self) -> bool {
        match self {
            Self::Ps1(m) => m.checkpoint_vram(),
            Self::Ps2(m) => m.gs().checkpoint_vram(),
        }
    }
    pub fn begin_field(&mut self) -> Option<u64> {
        match self {
            Self::Ps1(m) => m.begin_field(),
            Self::Ps2(m) => Some(m.begin_field()),
        }
    }
    pub fn run(&mut self, left: &mut u64, count: Option<&mut ps1::CpuWork>) -> Option<DiscRequest> {
        match self {
            Self::Ps1(m) => match count {
                Some(c) => m.run_counted::<true>(left, c),
                None => m.run_budget(left),
            }
            .map(DiscRequest::Cd2352),
            Self::Ps2(m) => m.run_budget(left),
        }
    }
    pub fn before_disc_io(&mut self) -> bool {
        match self {
            Self::Ps1(m) => m.before_disc_io(),
            Self::Ps2(m) => m.gs().frontend_boundary(),
        }
    }
    pub fn supply(&mut self, request: DiscRequest, data: &[u8; 2352], kind: Option<SectorFormat>) {
        match self {
            Self::Ps1(m) => {
                m.bus.io.cdrom.supply(data, kind);
                m.bus.io.latch_cdrom_irq()
            }
            Self::Ps2(m) => m.supply(request, data, kind.is_some()),
        }
    }
    pub fn halt(&self) -> Option<Halt> {
        match self {
            Self::Ps1(m) => m.halt(),
            Self::Ps2(m) => m.halt(),
        }
    }
    pub fn input(&mut self, port: usize, input: Option<input::Input>) {
        match self {
            Self::Ps1(m) => {
                m.set_controller(port, input.map(|i| i.controller));
                if let Some(i) = input {
                    m.set_input(port, i.buttons, i.sticks)
                }
            }
            Self::Ps2(m) => match input {
                Some(i) => m.input(port, Some(i.controller), i.buttons, i.sticks),
                None => m.input(port, None, 0, [128; 4]),
            },
        }
    }
    pub fn rumble(&self, port: usize) -> Rumble {
        match self {
            Self::Ps1(m) => m.rumble(port),
            Self::Ps2(m) => m.rumble(port),
        }
    }
    pub fn drain_audio(&mut self, dst: &mut [[i16; 2]]) -> usize {
        match self {
            Self::Ps1(m) => {
                let n = m.audio_frames();
                m.bus.io.drain_audio(&mut dst[..n]);
                n
            }
            Self::Ps2(m) => m.drain_audio(dst),
        }
    }
}
impl Session {
    pub(crate) fn memory_size(&self, id: u32) -> usize {
        use obelisk_abi::raw::{MEMORY_SAVE_RAM, MEMORY_SYSTEM_RAM};
        match (id, self.ps2) {
            (MEMORY_SYSTEM_RAM, false) => ps1::RAM_SIZE,
            (MEMORY_SYSTEM_RAM, true) => ps2::RAM_SIZE,
            (MEMORY_SAVE_RAM, false) => ps1::CARD_SIZE,
            (MEMORY_SAVE_RAM, true) => ps2::CARD_SIZE,
            _ => 0,
        }
    }
}
