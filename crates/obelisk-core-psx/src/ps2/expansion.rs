//! Disconnected expansion interfaces. Register locations and bit fields
//! follow PS2SDK dev9regs.h, DEV9C expansion-bay probing and iLinkman.
//! No host networking, storage or external FireWire nodes are exposed.
use emu_common::{probe, state_fields};

#[derive(Default, PartialEq)]
pub(super) struct Expansion {
    bay: u16,
    inhibit: bool,
    power: u16,
    link: Link,
}
state_fields!(Expansion, bay, inhibit, power, link);

impl Expansion {
    // Two 16-bit registers per word. DEV9C 0x30 has an expansion bay.
    // Its card detect input is active low. With an empty socket there
    // are no status changes to acknowledge and no downstream IRQ.
    pub(super) fn dev9(&mut self, offset: u32, write: Option<(u32, u32)>) -> u32 {
        let (value, lanes) = write.unwrap_or_default();
        let merge = |old: u16| (old & !(lanes as u16)) | (value & lanes) as u16;
        match offset {
            0 => {
                self.bay = merge(self.bay);
                u32::from(self.bay) | 1 << 16
            }
            4 => {
                if lanes & (1 << 16) != 0 {
                    self.inhibit = value & (1 << 16) != 0;
                }
                u32::from(self.inhibit) << 16
            }
            12 => {
                self.power = merge(self.power);
                u32::from(self.power) | 0x30 << 16
            }
            _ => unreachable!(),
        }
    }

    pub(super) fn ilink(&mut self, offset: u32, write: Option<(u32, u32)>) -> (u32, bool) {
        let was = self.link.pending();
        let data = self.link.access(offset, write);
        (data, !was && self.link.pending())
    }
}

const PHY_READ: u32 = 1 << 30;
const PHY_RESET: u32 = 1 << 29;
const SHUTDOWN: u32 = 0x40;
const ENABLE: u32 = 2;
const READY: u32 = 8;

#[derive(Default, PartialEq)]
struct Link {
    off: bool,
    enabled: bool,
    controls: [u32; 2],
    phy: [u8; 6],
    reply: u32,
    status: [u32; 3],
    mask: [u32; 3],
}
state_fields!(Link, off, enabled, controls, phy, reply, status, mask);

impl Link {
    fn pending(&self) -> bool {
        self.status.iter().zip(self.mask).any(|(s, m)| s & m != 0)
    }
    // PHY accesses finish on the control write. No external node can
    // supply data. A bus reset leaves just the local root on the bus.
    fn phy_command(&mut self, word: u32) {
        let addr = (word >> 24 & 15) as usize;
        let data = (word >> 16) as u8;
        let read = word >> 31 != 0;
        self.reply = 0;
        if !self.enabled || word >> 30 == 0 {
            return;
        }
        if read {
            let value = match addr {
                0 => 0x40, // local node 0, root
                2 => 1,    // one disconnected port
                1 | 3..=5 => self.phy[addr],
                _ => {
                    probe::gap("iLink-PHY-read", addr as u32);
                    0
                }
            };
            self.reply = ((addr as u32) << 8) | u32::from(value);
            self.status[0] |= PHY_READ;
        } else {
            match addr {
                1 | 5 => {
                    self.phy[addr] = data & !0x40;
                    if data & 0x40 != 0 {
                        self.status[0] |= PHY_RESET;
                        probe::gap("iLink-self-ID", 0);
                    }
                }
                4 => self.phy[4] = data,
                _ => probe::gap("iLink-PHY-write", addr as u32),
            }
        }
    }
    fn access(&mut self, offset: u32, write: Option<(u32, u32)>) -> u32 {
        let (value, lanes) = write.unwrap_or_default();
        let driven = value & lanes;
        let merge = |old: u32| old & !lanes | driven;
        if offset == 0x7c {
            if lanes & SHUTDOWN != 0 && self.off != (driven & SHUTDOWN != 0) {
                *self = Self {
                    off: driven & SHUTDOWN != 0,
                    ..Default::default()
                };
            }
            if driven & !SHUTDOWN != 0 {
                probe::gap("iLink-power", driven & !SHUTDOWN);
            }
            return if self.off { SHUTDOWN } else { 0 };
        }
        if self.off {
            return 0;
        }
        match offset {
            0x08 | 0x0c => {
                let index = ((offset - 8) >> 2) as usize;
                let mut v = merge(self.controls[index]);
                if index == 0 {
                    // Receive/transmit FIFO reset strobes. There are no
                    // packets or isochronous services in this model.
                    v &= !0x0300_0000;
                    if driven & 0x0020_0000 != 0 {
                        probe::gap("iLink-cycle-timer", 1);
                    }
                }
                self.controls[index] = v;
                v
            }
            0x10 => {
                if driven & 5 != 0 {
                    *self = Self::default()
                }
                if lanes & ENABLE != 0 {
                    self.enabled = driven & ENABLE != 0;
                }
                if self.enabled { ENABLE | READY } else { 0 }
            }
            0x14 => {
                if write.is_some() {
                    self.phy_command(driven);
                }
                self.reply
            }
            0x20..=0x34 => {
                let n = ((offset - 0x20) >> 3) as usize;
                if offset & 4 == 0 {
                    self.status[n] &= !driven;
                    self.status[n]
                } else {
                    self.mask[n] = merge(self.mask[n]);
                    self.mask[n]
                }
            }
            _ => {
                probe::register(0x1f808400 | offset, write.is_some());
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_common::state::{State, Stream};

    #[test]
    fn expansion_reset_and_pending_phy_survive_reload() {
        let mut first = Expansion::default();
        let write = |v| Some((v, u32::MAX));
        first.dev9(12, write(4));
        first.ilink(0x10, write(2));
        first.ilink(0x14, write(0x4140_0000));
        first.ilink(0x14, write(0x8100_0000));
        let mut buf = [0; 128];
        first.state(&mut Stream::Write(&mut buf)).unwrap();
        let mut second = Expansion::default();
        second.state(&mut Stream::Read(&buf)).unwrap();
        assert_eq!(second.dev9(12, None), 0x0030_0004);
        assert_eq!(second.ilink(0x20, None), (PHY_RESET | PHY_READ, false));
        assert_eq!(second.ilink(0x14, None).0 & 0xff, 0);
        assert!(second.ilink(0x24, write(PHY_RESET)).1);
        assert!(!second.ilink(0x24, write(PHY_RESET)).1);
        assert_eq!(second.ilink(0x20, write(PHY_RESET)), (PHY_READ, false));
        assert!(second.ilink(0x24, write(PHY_READ)).1);
        second.ilink(0x10, write(4));
        assert_eq!(second.ilink(0x20, None), (0, false));
    }
}
