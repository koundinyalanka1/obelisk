use crate::{Bus, Cop2, Cpu, Effect, Fault};

/// Pure decode information. PC-relative targets and register values are
/// always evaluated at execution time.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Integer {
    word: u32,
    op: u8,
    rs: u8,
    rt: u8,
    rd: u8,
}

const _: () = assert!(core::mem::size_of::<Integer>() == 8);

impl Integer {
    #[inline(always)]
    fn decode(word: u32) -> Self {
        let primary = (word >> 26) as u8;
        Self {
            word,
            op: if primary == 0 {
                64 | (word as u8 & 63)
            } else {
                primary
            },
            rs: ((word >> 21) & 31) as u8,
            rt: ((word >> 16) & 31) as u8,
            rd: ((word >> 11) & 31) as u8,
        }
    }
}

impl Cpu {
    #[inline(always)]
    pub(super) fn execute<B: Bus>(
        &mut self,
        bus: &mut B,
        word: u32,
        cop2: Option<&mut dyn Cop2>,
    ) -> Result<Effect, Fault> {
        let op = word >> 26;
        if op < 0x10 {
            return self.execute_integer(Integer::decode(word));
        }
        let rs = ((word >> 21) & 31) as u8;
        let rt = ((word >> 16) & 31) as u8;
        let rd = ((word >> 11) & 31) as u8;
        let s = self.reg(rs);
        let t = self.reg(rt);
        let signed = word as i16 as i32;
        match op {
            0x10 => self.execute_cop0(word, rs, rt, rd, t),
            0x12 | 0x32 | 0x3a => self.execute_cop2(bus, word, cop2),
            0x11 | 0x13 | 0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3b => {
                let num = (op & 3) as u8;
                Err(if num == 0 || !self.coprocessor_enabled(num) {
                    Fault::Coprocessor(num)
                } else {
                    Fault::Unsupported
                })
            }
            0x20..=0x26 | 0x28..=0x2b | 0x2e => {
                self.access_memory(bus, op, s.wrapping_add_signed(signed), rt, t)
            }
            _ => Err(Fault::Reserved),
        }
    }

    #[inline(always)]
    pub(super) fn burst_integer(&mut self, word: u32) -> Result<Effect, Fault> {
        // Fetch before lookup, including after DMA or a state load. A changed
        // word invalidates only the entry being consumed. A zero word is
        // handled by the caller as a no-op.
        debug_assert_ne!(word, 0);
        // An unsigned add or a fixed shift only needs fields from the live
        // word. Caching these common instructions evicts less frequent
        // operations in larger loops. Use the same ALU and retirement path.
        if word >> 26 != 0 || matches!(word & 63, 0x00 | 0x02 | 0x03 | 0x21) {
            return self.execute_integer(Integer::decode(word));
        }
        // Reuse identical instruction words across call sites. Fold the
        // register and function fields into the index. Check the entire live
        // word below even if another instruction used the same slot.
        let key = word ^ (word >> 9) ^ (word >> 17);
        let index = key as usize & (self.decoded.len() - 1);
        let slot = &mut self.decoded[index];
        if slot.word != word {
            *slot = Integer::decode(word);
        }
        let decoded = *slot;
        self.execute_integer(decoded)
    }

    #[inline(always)]
    fn execute_integer(&mut self, decoded: Integer) -> Result<Effect, Fault> {
        let Integer {
            word,
            op,
            rs,
            rt,
            rd,
        } = decoded;
        let s = self.regs[usize::from(rs & 31)];
        let t = self.regs[usize::from(rt & 31)];
        let imm = word & 0xffff;
        let signed = word as i16 as i32;
        let effect = match op {
            0x01 => {
                let taken = if rt & 1 == 0 {
                    (s as i32) < 0
                } else {
                    (s as i32) >= 0
                };
                let link = if matches!(rt, 16 | 17) { 31 } else { 0 };
                self.relative_branch(taken, signed, link)
            }
            0x02 | 0x03 => Effect::Branch {
                target: Some((self.next_pc & 0xf000_0000) | ((word & 0x03ff_ffff) << 2)),
                link: if op == 0x03 { 31 } else { 0 },
            },
            0x04 => self.relative_branch(s == t, signed, 0),
            0x05 => self.relative_branch(s != t, signed, 0),
            0x06 => self.relative_branch((s as i32) <= 0, signed, 0),
            0x07 => self.relative_branch((s as i32) > 0, signed, 0),
            0x08 => {
                let sum = (s as i32).checked_add(signed).ok_or(Fault::Overflow)?;
                Effect::Write(rt, sum as u32)
            }
            0x09 => Effect::Write(rt, s.wrapping_add_signed(signed)),
            0x0a => Effect::Write(rt, u32::from((s as i32) < signed)),
            0x0b => Effect::Write(rt, u32::from(s < signed as u32)),
            0x0c => Effect::Write(rt, s & imm),
            0x0d => Effect::Write(rt, s | imm),
            0x0e => Effect::Write(rt, s ^ imm),
            0x0f => Effect::Write(rt, imm << 16),
            _ => return self.special(word, rd, s, t, op & 63),
        };
        Ok(effect)
    }

    pub(super) fn relative_branch(&self, taken: bool, offset: i32, link: u8) -> Effect {
        Effect::Branch {
            target: taken.then_some(self.next_pc.wrapping_add((offset as u32) << 2)),
            link,
        }
    }

    #[inline(always)]
    fn special(
        &mut self,
        word: u32,
        rd: u8,
        s: u32,
        t: u32,
        function: u8,
    ) -> Result<Effect, Fault> {
        let shift = (word >> 6) & 31;
        let value = match function {
            0x00 => t << shift,
            0x02 => t >> shift,
            0x03 => ((t as i32) >> shift) as u32,
            0x04 => t << (s & 31),
            0x06 => t >> (s & 31),
            0x07 => ((t as i32) >> (s & 31)) as u32,
            0x08 | 0x09 => {
                return Ok(Effect::Branch {
                    target: Some(s),
                    link: if word & 1 != 0 { rd } else { 0 },
                });
            }
            0x0c => return Err(Fault::Syscall),
            0x0d => return Err(Fault::Break),
            0x10 => self.hi,
            0x11 => {
                self.hi = s;
                return Ok(Effect::Next);
            }
            0x12 => self.lo,
            0x13 => {
                self.lo = s;
                return Ok(Effect::Next);
            }
            0x18 | 0x19 => {
                let product = if word & 1 == 0 {
                    (i64::from(s as i32) * i64::from(t as i32)) as u64
                } else {
                    u64::from(s) * u64::from(t)
                };
                self.hi = (product >> 32) as u32;
                self.lo = product as u32;
                return Ok(Effect::Next);
            }
            0x1a => {
                let (n, d) = (s as i32, t as i32);
                if d == 0 {
                    self.hi = s;
                    self.lo = if n < 0 { 1 } else { u32::MAX };
                } else {
                    self.hi = n.wrapping_rem(d) as u32;
                    self.lo = n.wrapping_div(d) as u32;
                }
                return Ok(Effect::Next);
            }
            0x1b => {
                self.hi = s.checked_rem(t).unwrap_or(s);
                self.lo = s.checked_div(t).unwrap_or(u32::MAX);
                return Ok(Effect::Next);
            }
            0x20 => (s as i32).checked_add(t as i32).ok_or(Fault::Overflow)? as u32,
            0x21 => s.wrapping_add(t),
            0x22 => (s as i32).checked_sub(t as i32).ok_or(Fault::Overflow)? as u32,
            0x23 => s.wrapping_sub(t),
            0x24 => s & t,
            0x25 => s | t,
            0x26 => s ^ t,
            0x27 => !(s | t),
            0x2a => u32::from((s as i32) < (t as i32)),
            0x2b => u32::from(s < t),
            _ => return Err(Fault::Reserved),
        };
        Ok(Effect::Write(rd, value))
    }
}
