use cpu_r3000a::BusFault;

use crate::RAM_SIZE;
use crate::gpu::Gpu;

#[cfg(test)]
mod tests;

const ADDRESS_MASK: u32 = 0x00ff_ffff;
const BUSY: u32 = 1 << 24;
const FORCE_START: u32 = 1 << 28;
const BUS_ERROR: u32 = 1 << 15;
const MASTER_ENABLE: u32 = 1 << 23;
const FLAGS: u32 = 0x7f00_0000;
const MASTER_FLAG: u32 = 1 << 31;
const LIST_HEADER_TICKS: u32 = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Port {
    Gpu,
    Otc,
}

impl Port {
    fn number(self) -> u32 {
        match self {
            Self::Gpu => 2,
            Self::Otc => 6,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Register {
    Address(Port),
    Block(Port),
    Control(Port),
    Priority,
    Interrupt,
}

impl Register {
    pub(super) fn decode(addr: u32) -> Option<Self> {
        let port = match addr & !15 {
            0x1f80_10a0 => Port::Gpu,
            0x1f80_10e0 => Port::Otc,
            _ => {
                return match addr {
                    0x1f80_10f0 => Some(Self::Priority),
                    0x1f80_10f4 => Some(Self::Interrupt),
                    _ => None,
                };
            }
        };
        match addr & 15 {
            0 => Some(Self::Address(port)),
            4 => Some(Self::Block(port)),
            8 | 12 => Some(Self::Control(port)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Burst,
    Slice,
    List,
}

#[derive(Default)]
struct Channel {
    madr: u32,
    bcr: u32,
    chcr: u32,
    addr: u32,
    remaining: u32,
    next_node: u32,
}

impl Channel {
    fn reads_ram(&self) -> bool {
        self.chcr & 1 != 0
    }

    fn mode(&self) -> Result<Mode, BusFault> {
        if self.chcr & ((1 << 29) | (1 << 8)) != 0 {
            return Err(BusFault::Unsupported);
        }
        match (self.chcr >> 9) & 3 {
            0 => Ok(Mode::Burst),
            1 => Ok(Mode::Slice),
            2 if self.chcr & 3 == 1 => Ok(Mode::List),
            _ => Err(BusFault::Unsupported),
        }
    }
}

pub(super) struct Dma {
    channels: [Channel; 2],
    dpcr: u32,
    dicr: u32,
    armed: bool,
    cpu_turn: bool,
    irq_edge: bool,
}

impl Dma {
    pub(super) fn new() -> Self {
        Self {
            channels: [
                Channel::default(),
                Channel {
                    chcr: 2,
                    ..Default::default()
                },
            ],
            dpcr: 0x0765_4321,
            dicr: 0,
            armed: false,
            cpu_turn: false,
            irq_edge: false,
        }
    }

    pub(super) fn read(&self, reg: Register) -> u32 {
        match reg {
            Register::Address(p) => self.channels[p as usize].madr,
            Register::Block(p) => self.channels[p as usize].bcr,
            Register::Control(p) => self.channels[p as usize].chcr,
            Register::Priority => self.dpcr,
            Register::Interrupt => self.dicr,
        }
    }

    pub(super) fn write(&mut self, reg: Register, value: u32, mask: u32) {
        let merged = (self.read(reg) & !mask) | (value & mask);
        match reg {
            Register::Address(p) => self.channels[p as usize].madr = merged & ADDRESS_MASK,
            Register::Block(p) => self.channels[p as usize].bcr = merged,
            Register::Control(p) => {
                let ch = &mut self.channels[p as usize];
                ch.chcr = match p {
                    Port::Gpu => merged & 0x7177_0703,
                    Port::Otc => (merged & 0x5100_0000) | 2,
                };
                if ch.chcr & BUSY == 0 {
                    ch.remaining = 0;
                }
                self.update_armed();
            }
            Register::Priority => {
                self.dpcr = merged;
                self.update_armed();
            }
            Register::Interrupt => {
                let flags = self.dicr & FLAGS & !(value & mask);
                self.set_dicr((merged & 0x00ff_803f) | flags);
            }
        }
    }

    fn set_dicr(&mut self, bits: u32) {
        let level = bits & BUS_ERROR != 0 || (bits & MASTER_ENABLE != 0 && bits & FLAGS != 0);
        self.irq_edge |= level && self.dicr & MASTER_FLAG == 0;
        self.dicr = (bits & !MASTER_FLAG) | if level { MASTER_FLAG } else { 0 };
    }

    pub(super) fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.irq_edge)
    }

    fn enabled(&self, port: Port) -> bool {
        self.dpcr & (8 << (4 * port.number())) != 0 && self.channels[port as usize].chcr & BUSY != 0
    }

    fn update_armed(&mut self) {
        self.armed = self.enabled(Port::Gpu) || self.enabled(Port::Otc);
        if !self.armed {
            self.cpu_turn = false;
        }
    }

    pub(super) fn armed(&self) -> bool {
        self.armed
    }

    fn eligible(&self, port: Port, gpu: &Gpu) -> bool {
        let ch = &self.channels[port as usize];
        self.enabled(port)
            && (ch.remaining != 0
                || ch.chcr & FORCE_START != 0
                || (port == Port::Gpu && gpu.dma_ready(ch.reads_ram())))
    }

    fn select(&self, gpu: &Gpu) -> Option<Port> {
        let gpu_ready = self.eligible(Port::Gpu, gpu);
        let otc_ready = self.eligible(Port::Otc, gpu);
        if otc_ready && (!gpu_ready || ((self.dpcr >> 24) & 7) <= ((self.dpcr >> 8) & 7)) {
            Some(Port::Otc)
        } else if gpu_ready {
            Some(Port::Gpu)
        } else {
            None
        }
    }

    fn stop(&mut self, port: Port) {
        let ch = &mut self.channels[port as usize];
        ch.chcr &= !(BUSY | FORCE_START);
        ch.remaining = 0;
        self.update_armed();
    }

    fn bus_error(&mut self, port: Port) {
        self.stop(port);
        self.set_dicr(self.dicr | BUS_ERROR);
    }

    fn end_unit(&mut self, port: Port, mode: Mode) {
        let ch = &mut self.channels[port as usize];
        let done = match mode {
            Mode::Burst => true,
            Mode::Slice => {
                ch.madr = ch.addr;
                ch.bcr = ch.bcr.wrapping_sub(1 << 16);
                ch.bcr >> 16 == 0
            }
            Mode::List => {
                ch.madr = ch.next_node;
                ch.madr == ADDRESS_MASK
            }
        };
        if done {
            self.stop(port);
        } else {
            self.cpu_turn = true;
        }
        let bit = 1 << port.number();
        if self.dicr & (bit << 16) != 0 && (done || self.dicr & bit != 0) {
            self.set_dicr(self.dicr | (bit << 24));
        }
    }

    pub(super) fn step(&mut self, ram: &mut [u8], gpu: &mut Gpu) -> Result<Option<u32>, BusFault> {
        if core::mem::take(&mut self.cpu_turn) {
            return Ok(None);
        }
        let Some(port) = self.select(gpu) else {
            return Ok(None);
        };
        let ch = &mut self.channels[port as usize];
        let mode = ch.mode()?;
        if ch.remaining == 0 {
            ch.addr = ch.madr & !3;
            ch.chcr &= !FORCE_START;
            if mode == Mode::List {
                let Some(word) = ram_word(ram, ch.addr) else {
                    self.bus_error(port);
                    return Ok(Some(1));
                };
                let header = u32::from_le_bytes(*word);
                ch.next_node = header & ADDRESS_MASK;
                ch.remaining = header >> 24;
                ch.addr = (ch.addr + 4) & ADDRESS_MASK;
                if ch.remaining == 0 {
                    self.end_unit(port, mode);
                }
                return Ok(Some(LIST_HEADER_TICKS));
            }
            ch.remaining = u32::from((ch.bcr as u16).wrapping_sub(1)) + 1;
        }

        let Some(word) = ram_word(ram, ch.addr) else {
            self.bus_error(port);
            return Ok(Some(1));
        };
        let next = (if ch.chcr & 2 != 0 {
            ch.addr.wrapping_sub(4)
        } else {
            ch.addr + 4
        }) & ADDRESS_MASK;
        let mut ticks = 1;
        match port {
            Port::Otc => {
                *word = (if ch.remaining == 1 {
                    ADDRESS_MASK
                } else {
                    next
                })
                .to_le_bytes()
            }
            Port::Gpu if ch.reads_ram() => ticks += gpu.write_gp0(u32::from_le_bytes(*word))?,
            Port::Gpu => *word = gpu.read_gp0()?.to_le_bytes(),
        }
        ch.addr = next;
        ch.remaining -= 1;
        if ch.remaining == 0 {
            self.end_unit(port, mode);
        }
        Ok(Some(ticks))
    }
}

fn ram_word(ram: &mut [u8], addr: u32) -> Option<&mut [u8; 4]> {
    if addr >= 0x0080_0000 {
        return None;
    }
    let offset = addr as usize & (RAM_SIZE - 4);
    ram.get_mut(offset..offset + 4)?.try_into().ok()
}
