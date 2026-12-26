//! IOP USB host with two disconnected ports. Register layout and timing
//! follow OpenHCI 1.0a sections 5 and 7. An operational host generates USB
//! frames even when there are no functions on the bus.
use emu_common::state_fields;

const MASTER: u32 = 1 << 31;
const EVENTS: u32 = 0x4000_007f;
const SOF: u32 = 1 << 2;
const OVERFLOW: u32 = 1 << 5;
// 36.864 MHz IOP and 12 MHz full-speed USB, in common integer units.
const TICK: u32 = 125;
const BIT: u32 = 384;

pub(super) struct Ohci {
    control: u32,
    status: u32,
    enable: u32,
    hcca: u32,
    heads: [u32; 4],
    interval: u32,
    periodic: u32,
    threshold: u32,
    frame: u16,
    remaining: u32,
    toggle: u32,
}

state_fields!(Ohci, control, status, enable, hcca, heads, interval, periodic, threshold,
    frame, remaining, toggle;
    |s| s.remaining > 0 && s.remaining <= 0x4000 * BIT
       && s.hcca & 255 == 0 && s.toggle & !MASTER == 0);

impl Default for Ohci {
    fn default() -> Self {
        Self {
            control: 0,
            status: 0,
            enable: 0,
            hcca: 0,
            heads: [0; 4],
            interval: 11999,
            periodic: 0,
            threshold: 0x628,
            frame: 0,
            remaining: 12000 * BIT,
            toggle: 0,
        }
    }
}

impl Ohci {
    fn active(&self) -> bool {
        self.control & 0xc0 == 0x80
    }

    fn irq(&self) -> bool {
        self.enable & MASTER != 0 && self.enable & self.status & EVENTS != 0
    }

    pub(super) fn deadline(&self) -> u32 {
        if self.active() {
            self.remaining.div_ceil(TICK)
        } else {
            u32::MAX
        }
    }

    fn period(&self) -> u32 {
        ((self.interval & 0x3fff) + 1) * BIT
    }

    /// Only an interrupt edge latches I_STAT. The host's own event bits
    /// persist until the driver acknowledges them.
    pub(super) fn advance(&mut self, ticks: u32, ram: &mut [u8]) -> bool {
        if !self.active() {
            return false;
        }
        let elapsed = u64::from(ticks) * u64::from(TICK);
        if elapsed < u64::from(self.remaining) {
            self.remaining -= elapsed as u32;
            return false;
        }
        let before = self.irq();
        let extra = elapsed - u64::from(self.remaining);
        let period = self.period();
        self.remaining = period - (extra % u64::from(period)) as u32;
        self.toggle = self.interval & MASTER;
        let frames = 1 + extra / u64::from(period);
        if frames + u64::from(self.frame & 0x7fff) >= 0x8000 {
            self.status |= OVERFLOW;
        }
        self.frame = self.frame.wrapping_add(frames as u16);
        self.status |= SOF;
        // HccaFrameNumber occupies a halfword. The following halfword
        // is padding. Leave the driver's interrupt table and done head alone.
        if self.hcca != 0 {
            let at = (self.hcca as usize & 0x1fff00) + 0x80;
            ram[at..at + 2].copy_from_slice(&self.frame.to_le_bytes());
        }
        !before && self.irq()
    }

    pub(super) fn access(&mut self, offset: u32, write: Option<(u32, u32)>) -> (u32, bool) {
        let before = self.irq();
        let (v, mask) = write.unwrap_or_default();
        let bits = v & mask;
        let merge = |dst: &mut u32, valid: u32| {
            *dst = (*dst & !mask) | (bits & valid);
            *dst
        };
        let value = match offset {
            0 => 0x10,
            4 => {
                let active = self.active();
                merge(&mut self.control, 0x7ff);
                if !active && self.active() {
                    self.remaining = self.period();
                    self.toggle = self.interval & MASTER;
                }
                self.control
            }
            8 => {
                if bits & 1 != 0 {
                    // Software reset returns the controller to USBSuspend.
                    *self = Self {
                        control: 0xc0 | self.control & 0x100,
                        ..Self::default()
                    };
                }
                if bits & 6 != 0 {
                    emu_common::probe::gap("USB-OHCI-list", bits & 6);
                }
                0
            }
            0x0c => {
                self.status &= !(bits & EVENTS);
                self.status
            }
            0x10 => {
                self.enable |= bits & (MASTER | EVENTS);
                self.enable
            }
            0x14 => {
                self.enable &= !bits;
                self.enable
            }
            0x18 => merge(&mut self.hcca, !255),
            0x1c | 0x30 => 0,
            0x20..=0x2c => merge(&mut self.heads[(offset as usize - 0x20) / 4], !15),
            0x34 => merge(&mut self.interval, 0xffff_3fff),
            0x38 => self.toggle | ((self.remaining - 1) / BIT),
            0x3c => u32::from(self.frame),
            0x40 => merge(&mut self.periodic, 0x3fff),
            0x44 => merge(&mut self.threshold, 0xfff),
            // Two always-powered ports. No connect, reset or power change
            // events for devices that aren't attached.
            0x48 => 2 | 1 << 9,
            0x4c | 0x50 => 0,
            0x54 | 0x58 => 1 << 8,
            _ => unreachable!(),
        };
        (value, !before && self.irq())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_common::state::{State, Stream};

    #[test]
    fn usb_ohci_saved_fraction_and_one_irq_per_rising_edge() {
        let mut host = Ohci::default();
        let mut ram = [0u8; 512];
        host.access(0x18, Some((256, !0)));
        host.access(0x34, Some((MASTER | 10, !0)));
        host.access(4, Some((0x80, !0)));
        assert_eq!(host.deadline(), 34);
        assert!(!host.advance(33, &mut ram));
        let mut snapshot = [0; 128];
        host.state(&mut Stream::Write(&mut snapshot)).unwrap();
        let mut other = Ohci::default();
        other.state(&mut Stream::Read(&snapshot)).unwrap();
        assert_eq!(other.deadline(), 1);
        assert!(!other.advance(1, &mut ram));
        assert_eq!(other.access(0x38, None).0, MASTER | 10);
        assert_eq!(ram[384], 1);
        // An already pending SOF can assert the line when it is enabled.
        assert!(other.access(0x10, Some((MASTER | SOF, !0))).1);
        assert!(!other.advance(34, &mut ram));
        assert!(!other.access(0xc, Some((SOF, !0))).1);
        assert!(other.advance(34, &mut ram));
        other.advance(11 * 384 - 102, &mut ram);
        assert_eq!(other.frame, 125);
        assert_eq!(other.remaining, 11 * BIT);
    }

    #[test]
    fn usb_ohci_overflow_on_both_frame_high_bit_transitions() {
        let mut host = Ohci::default();
        let mut ram = [0u8; 512];
        host.access(0x10, Some((MASTER | OVERFLOW, !0)));
        host.access(4, Some((0x80, !0)));
        for (start, next) in [(0x7fff, 0x8000), (0xffff, 0)] {
            host.frame = start;
            assert!(host.advance(36864, &mut ram));
            assert_eq!(host.frame, next);
            host.access(0xc, Some((OVERFLOW, !0)));
        }
    }
}
