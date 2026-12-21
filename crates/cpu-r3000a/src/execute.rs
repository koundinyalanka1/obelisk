use crate::{Bus, Cop2, Cpu, Effect, Fault};

/// Decode fields for SPECIAL instructions. Register values and jump targets
/// are always evaluated from the live registers.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Special {
    word: u32,
    function: u8,
    rs: u8,
    rt: u8,
    rd: u8,
}

const _: () = assert!(core::mem::size_of::<Special>() == 8);

impl Special {
    #[inline(always)]
    fn decode(word: u32) -> Self {
        debug_assert_eq!(word >> 26, 0);
        Self {
            word,
            function: word as u8 & 63,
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
            return if op == 0 {
                self.execute_special::<false>(word)
            } else {
                Self::primary_integer(&self.regs, word, op, self.next_pc)
            };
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
    pub(super) fn burst_integer(&mut self, word: u32, next_pc: u32) -> Result<Effect, Fault> {
        // Immediate and branch instructions have no rd field. Keep their
        // operands separate from the cached SPECIAL representation.
        let op = word >> 26;
        if op != 0 {
            return Self::primary_integer(&self.regs, word, op, next_pc);
        }
        debug_assert_ne!(word, 0);
        self.execute_special::<true>(word)
    }

    #[inline(always)]
    fn execute_special<const CACHE: bool>(&mut self, word: u32) -> Result<Effect, Fault> {
        // Common integer operations bypass the decode cache.
        // Read the operands before retirement commits any delayed load.
        let rt = ((word >> 16) & 31) as usize;
        let shift = (word >> 6) & 31;
        let (s, t) = (self.regs[((word >> 21) & 31) as usize], self.regs[rt]);
        let value = match word & 63 {
            0x00 => self.regs[rt] << shift,
            0x02 => self.regs[rt] >> shift,
            0x03 => ((self.regs[rt] as i32) >> shift) as u32,
            0x21 => s.wrapping_add(t),
            0x23 => s.wrapping_sub(t),
            0x24 => s & t,
            0x25 => s | t,
            0x26 => s ^ t,
            0x27 => !(s | t),
            0x2a => u32::from((s as i32) < (t as i32)),
            0x2b => u32::from(s < t),
            _ => {
                let decoded = if CACHE {
                    self.cached_special(word)
                } else {
                    Special::decode(word)
                };
                return self.execute_other_special(decoded);
            }
        };
        Ok(Effect::Write(((word >> 11) & 31) as u8, value))
    }

    #[inline(always)]
    fn cached_special(&mut self, word: u32) -> Special {
        // Reuse identical instruction words across call sites. Fold the
        // register and function fields into the index. Check the entire live
        // word below even if another instruction used the same slot.
        let key = word ^ (word >> 9) ^ (word >> 17);
        let index = key as usize & (self.decoded.len() - 1);
        let slot = &mut self.decoded[index];
        if slot.word != word {
            *slot = Special::decode(word);
        }
        *slot
    }

    #[inline(always)]
    pub(super) fn primary_integer(
        regs: &[u32; 32],
        word: u32,
        op: u32,
        next_pc: u32,
    ) -> Result<Effect, Fault> {
        debug_assert!((1..=0x0f).contains(&op));
        let rs = ((word >> 21) & 31) as usize;
        let rt = ((word >> 16) & 31) as u8;
        let s = regs[rs];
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
                Self::branch_at(next_pc, taken, signed, link)
            }
            0x02 | 0x03 => Effect::Branch {
                target: Some((next_pc & 0xf000_0000) | ((word & 0x03ff_ffff) << 2)),
                link: if op == 0x03 { 31 } else { 0 },
            },
            0x04 => Self::branch_at(next_pc, s == regs[rt as usize], signed, 0),
            0x05 => Self::branch_at(next_pc, s != regs[rt as usize], signed, 0),
            0x06 => Self::branch_at(next_pc, (s as i32) <= 0, signed, 0),
            0x07 => Self::branch_at(next_pc, (s as i32) > 0, signed, 0),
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
            _ => return Err(Fault::Reserved),
        };
        Ok(effect)
    }

    pub(super) fn relative_branch(&self, taken: bool, offset: i32, link: u8) -> Effect {
        Self::branch_at(self.next_pc, taken, offset, link)
    }
    fn branch_at(next_pc: u32, taken: bool, offset: i32, link: u8) -> Effect {
        Effect::Branch {
            target: taken.then_some(next_pc.wrapping_add((offset as u32) << 2)),
            link,
        }
    }

    #[inline(always)]
    fn execute_other_special(&mut self, decoded: Special) -> Result<Effect, Fault> {
        let Special {
            word,
            function,
            rs,
            rt,
            rd,
        } = decoded;
        let s = self.regs[usize::from(rs & 31)];
        let t = self.regs[usize::from(rt & 31)];
        let value = match function {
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
            0x1a | 0x1b => {
                self.divide(s, t, function == 0x1a);
                return Ok(Effect::Next);
            }
            0x20 => (s as i32).checked_add(t as i32).ok_or(Fault::Overflow)? as u32,
            0x22 => (s as i32).checked_sub(t as i32).ok_or(Fault::Overflow)? as u32,
            _ => return Err(Fault::Reserved),
        };
        Ok(Effect::Write(rd, value))
    }

    // Division has separate zero and signed-overflow rules. Share the
    // uncommon paths across the scalar, burst and period decoders.
    #[inline(never)]
    fn divide(&mut self, s: u32, t: u32, signed: bool) {
        if t == 0 {
            self.hi = s;
            self.lo = if signed && (s as i32) < 0 {
                1
            } else {
                u32::MAX
            };
        } else if signed {
            let (n, d) = (s as i32, t as i32);
            self.hi = n.wrapping_rem(d) as u32;
            self.lo = n.wrapping_div(d) as u32;
        } else {
            self.hi = s % t;
            self.lo = s / t;
        }
    }
}
