use crate::{Bus, Cpu, Effect, Fault, PlainMemory, Width};

/// COP0 writes and exceptions end a burst. Keep privilege separate
/// from alignment so byte and merge operations still accept every lane.
#[derive(Clone, Copy)]
pub(super) struct BurstAccess {
    pub(super) privilege: u32,
    scalar_data: bool,
}

impl Cpu {
    pub(super) fn burst_access(&self) -> BurstAccess {
        BurstAccess {
            privilege: if self.user_mode() { 1 << 31 } else { 0 },
            scalar_data: self.unsupported_data_mode() || self.isolated(),
        }
    }

    #[inline(always)]
    pub(super) fn plain_memory(
        &self,
        bus: &mut impl PlainMemory,
        word: u32,
        op: u32,
        wait: &mut u32,
        access: BurstAccess,
        elapsed: Option<u32>,
    ) -> Result<Effect, Fault> {
        if !matches!(op, 0x20..=0x26 | 0x28..=0x2b | 0x2e) {
            return Err(Fault::Unsupported);
        }
        let base = self.regs[((word >> 21) & 31) as usize];
        let address = base.wrapping_add_signed(i32::from(word as i16));
        let rt = ((word >> 16) & 31) as u8;
        let alignment = match op {
            0x23 | 0x2b => 3,
            0x21 | 0x25 | 0x29 => 1,
            _ => 0,
        };
        if access.scalar_data {
            self.check_data_address(address, alignment, op >= 0x28)?;
            return self.indirect_access(bus, op, address, rt, wait, elapsed);
        }
        if address & (access.privilege | alignment) != 0 {
            return Err(Fault::Unsupported);
        }
        if let Some((bytes, read_wait)) = bus.timed_word(address & !3) {
            // Aligned words cover every byte. Avoid subword lane selection
            // and avoid reading a store destination to preserve zero bytes.
            if op == 0x23 {
                *wait = read_wait;
                return Ok(Effect::Load(
                    rt,
                    if rt == 0 {
                        0
                    } else {
                        u32::from_le_bytes(*bytes)
                    },
                ));
            }
            if op == 0x2b {
                *bytes = self.regs[rt as usize].to_le_bytes();
                return Ok(Effect::Next);
            }
            if op < 0x28 {
                *wait = read_wait;
            }
            let lane = (address & 3) * 8;
            let t = self.regs[rt as usize];
            let word = u32::from_le_bytes(*bytes);
            let shifted = word >> lane;
            let value = match op {
                0x20 => shifted as i8 as i32 as u32,
                0x21 => shifted as i16 as i32 as u32,
                0x24 => shifted & 255,
                0x25 => shifted & 65535,
                0x22 | 0x26 => self.merge_word(op, lane, rt, t, word),
                _ => {
                    let (value, mask) = match op {
                        0x28 => (t << lane, 255 << lane),
                        0x29 => (t << lane, 65535 << lane),
                        0x2a => (t >> (24 - lane), u32::MAX >> (24 - lane)),
                        0x2e => (t << lane, u32::MAX << lane),
                        _ => unreachable!(),
                    };
                    *bytes = ((word & !mask) | (value & mask)).to_le_bytes();
                    return Ok(Effect::Next);
                }
            };
            return Ok(Effect::Load(rt, if rt == 0 { 0 } else { value }));
        }
        self.indirect_access(bus, op, address, rt, wait, elapsed)
    }

    // Adjacent LWL/LWR instructions can merge into an uncommitted load.
    // Keep the forwarding and masks in one place for bursts and steps.
    #[inline(never)]
    fn merge_word(&self, op: u32, lane: u32, rt: u8, current: u32, word: u32) -> u32 {
        let old = if rt != 0 && self.pending.reg == rt {
            self.pending.value
        } else {
            current
        };
        if op == 0x22 {
            let shift = 24 - lane;
            (word << shift) | (old & !(u32::MAX << shift))
        } else {
            (word >> lane) | (old & !(u32::MAX >> lane))
        }
    }

    // A register or a board without a direct word mapping needs the full
    // decoder. Share it between the LW and general paths to keep the
    // instruction loop compact.
    #[inline(never)]
    fn indirect_access(
        &self,
        bus: &mut impl PlainMemory,
        op: u32,
        address: u32,
        rt: u8,
        wait: &mut u32,
        elapsed: Option<u32>,
    ) -> Result<Effect, Fault> {
        if matches!(op, 0x20 | 0x21 | 0x23..=0x25) {
            let width = match op {
                0x20 | 0x24 => Width::Byte,
                0x21 | 0x25 => Width::Half,
                _ => Width::Word,
            };
            let value = match elapsed {
                Some(ticks) => bus.timed_load(address, width, ticks),
                None => bus.stable_load(address, width),
            };
            if let Some(value) = value {
                let value = match op {
                    0x20 => value as i8 as i32 as u32,
                    0x21 => value as i16 as i32 as u32,
                    _ => value,
                };
                return Ok(Effect::Load(rt, if rt == 0 { 0 } else { value }));
            }
        }
        if !bus.is_ram(address) {
            return Err(Fault::Unsupported);
        }
        if op < 0x28 {
            *wait = bus.load_wait(address);
        }
        self.access_memory(bus, op, address, rt, self.reg(rt))
    }

    pub(super) fn check_data_address(
        &self,
        addr: u32,
        align_mask: u32,
        store: bool,
    ) -> Result<(), Fault> {
        self.check_address(addr, align_mask, store)?;
        // Loads from the isolated cache are not modeled.
        if self.unsupported_data_mode() || (self.isolated() && !store) {
            return Err(Fault::Unsupported);
        }
        Ok(())
    }

    /// Whether a checked store went to the isolated cache instead of memory.
    pub(super) fn isolated_store<B: Bus>(&self, bus: &mut B, addr: u32) -> Result<bool, Fault> {
        if self.isolated() {
            bus.isolated_store(addr)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn access_memory<B: Bus>(
        &self,
        bus: &mut B,
        op: u32,
        addr: u32,
        rt: u8,
        t: u32,
    ) -> Result<Effect, Fault> {
        let align_mask = match op {
            0x21 | 0x25 | 0x29 => 1,
            0x23 | 0x2b => 3,
            _ => 0,
        };
        self.check_data_address(addr, align_mask, op >= 0x28)?;
        if op >= 0x28 && self.isolated_store(bus, addr)? {
            return Ok(Effect::Next);
        }
        if rt == 0 && op < 0x28 {
            let (at, width) = match op {
                0x20 | 0x24 => (addr, Width::Byte),
                0x21 | 0x25 => (addr, Width::Half),
                0x23 => (addr, Width::Word),
                0x22 | 0x26 => (addr & !3, Width::Word),
                _ => return Err(Fault::Reserved),
            };
            bus.read_discarded(at, width)?;
            return Ok(Effect::Load(0, 0));
        }
        let value = match op {
            0x20 => bus.read(addr, Width::Byte)? as i8 as i32 as u32,
            0x21 => bus.read(addr, Width::Half)? as i16 as i32 as u32,
            0x23 => bus.read(addr, Width::Word)?,
            0x24 => bus.read(addr, Width::Byte)? & 0xff,
            0x25 => bus.read(addr, Width::Half)? & 0xffff,
            0x22 | 0x26 => {
                let word = bus.read(addr & !3, Width::Word)?;
                self.merge_word(op, (addr & 3) * 8, rt, t, word)
            }
            0x28 | 0x29 | 0x2b => {
                match op {
                    0x28 => bus.write_byte(addr, t)?,
                    0x29 => bus.write(addr, Width::Half, t & 0xffff)?,
                    _ => bus.write(addr, Width::Word, t)?,
                }
                return Ok(Effect::Next);
            }
            0x2a | 0x2e => {
                let byte = addr & 3;
                let (value, lanes) = if op == 0x2a {
                    (t >> ((3 - byte) * 8), 0xf >> (3 - byte))
                } else {
                    (t << (byte * 8), (0xf << byte) & 0xf)
                };
                bus.write_masked32(addr & !3, value, lanes)?;
                return Ok(Effect::Next);
            }
            _ => return Err(Fault::Reserved),
        };
        Ok(Effect::Load(rt, value))
    }
}
