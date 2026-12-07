use crate::{Bus, Cpu, Effect, Fault, Width};

impl Cpu {
    pub(super) fn check_data_address(
        &self,
        addr: u32,
        align_mask: u32,
        store: bool,
    ) -> Result<(), Fault> {
        self.check_address(addr, align_mask, store)?;
        if self.unsupported_data_mode() {
            return Err(Fault::Unsupported);
        }
        Ok(())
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
                let (width, value) = match op {
                    0x28 => (Width::Byte, t & 0xff),
                    0x29 => (Width::Half, t & 0xffff),
                    _ => (Width::Word, t),
                };
                bus.write(addr, width, value)?;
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
