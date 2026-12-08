use crate::{Bus, Cpu, Effect, Fault, Width};

impl Cpu {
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
                let old = if rt != 0 && self.pending.reg == rt {
                    self.pending.value
                } else {
                    t
                };
                let byte = addr & 3;
                if op == 0x22 {
                    let shift = (3 - byte) * 8;
                    (word << shift) | (old & !(u32::MAX << shift))
                } else {
                    let shift = byte * 8;
                    (word >> shift) | (old & !(u32::MAX >> shift))
                }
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
