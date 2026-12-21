//! Host-only burst decode. The key includes the live instruction, so
//! aliases, DMA, self-modification and state restores need no invalidation.
use crate::{Cpu, sx};

#[derive(Clone, Copy)]
pub struct DecodedOp {
    word: u32,
    pub(crate) code: u8,
    pub(crate) rs: u8,
    pub(crate) rt: u8,
    dest: u8,
}

impl DecodedOp {
    #[inline]
    pub fn new(word: u32) -> Self {
        let op = (word >> 26) as u8;
        let rt = (word >> 16 & 31) as u8;
        // Flatten SPECIAL into the second half of the dispatch table.
        let code = if op == 0 { 64 + (word & 63) as u8 } else { op };
        Self {
            word,
            code,
            rs: (word >> 21 & 31) as u8,
            rt,
            dest: if op == 0 { (word >> 11 & 31) as u8 } else { rt },
        }
    }

    #[inline(always)]
    pub(crate) fn integer(self, cpu: &mut Cpu, pipe: &mut Pipeline) -> bool {
        let w = self.word;
        let a = cpu.gpr[self.rs as usize] as u64;
        let b = cpu.gpr[self.rt as usize] as u64;
        let shift = w >> 6 & 31;
        let imm = w as i16 as i64;
        let value = match self.code {
            2..=7 | 20..=23 | 72 | 73 => {
                let link = sx(pipe.pc.wrapping_add(8));
                pipe.advance();
                pipe.delay = true;
                match self.code {
                    2 | 3 => {
                        if self.code == 3 {
                            cpu.write(31, link);
                        }
                        pipe.next_pc = pipe.pc & 0xf0000000 | (w << 2) & 0x0fffffff;
                    }
                    72 | 73 => {
                        if self.code == 73 {
                            cpu.write(self.dest as usize, link);
                        }
                        pipe.next_pc = a as u32;
                    }
                    _ => {
                        let taken = match self.code & 3 {
                            0 => a == b,
                            1 => a != b,
                            2 => (a as i64) <= 0,
                            _ => (a as i64) > 0,
                        };
                        if taken {
                            pipe.next_pc = pipe.pc.wrapping_add_signed(imm as i32 * 4);
                        } else if self.code >= 20 {
                            // A failed likely branch annuls its slot.
                            pipe.advance();
                        }
                    }
                }
                return true;
            }
            9 => sx((a as u32).wrapping_add(imm as u32)),
            10 => u64::from((a as i64) < imm),
            11 => u64::from(a < imm as u64),
            12 => a & u64::from(w as u16),
            13 => a | u64::from(w as u16),
            14 => a ^ u64::from(w as u16),
            15 => sx(w << 16),
            25 => a.wrapping_add(imm as u64),
            64 => sx((b as u32) << shift),
            66 => sx((b as u32) >> shift),
            67 => (b as i32 >> shift) as u64,
            97 => sx((a as u32).wrapping_add(b as u32)),
            99 => sx((a as u32).wrapping_sub(b as u32)),
            100 => a & b,
            101 => a | b,
            102 => a ^ b,
            103 => !(a | b),
            106 => u64::from((a as i64) < b as i64),
            107 => u64::from(a < b),
            109 => a.wrapping_add(b),
            111 => a.wrapping_sub(b),
            _ => return false,
        };
        cpu.write(self.dest as usize, value);
        pipe.advance();
        true
    }
}

/// Eight 4 KiB instruction pages. A slot can be shared by identical words
/// on different pages because branch targets are resolved at retirement.
pub struct DecodeCache([DecodedOp; 8192]);
impl Default for DecodeCache {
    fn default() -> Self {
        Self([DecodedOp::new(0); 8192])
    }
}
impl DecodeCache {
    #[inline(always)]
    pub fn decode(&mut self, address: u32, word: u32) -> DecodedOp {
        let slot = &mut self.0[((address >> 2 ^ address >> 15 << 10) & 8191) as usize];
        if slot.word != word {
            *slot = DecodedOp::new(word);
        }
        *slot
    }
}

pub(crate) struct Pipeline {
    pub pc: u32,
    pub next_pc: u32,
    pub delay: bool,
}
impl Pipeline {
    pub fn read(cpu: &Cpu) -> Self {
        Self {
            pc: cpu.pc,
            next_pc: cpu.next_pc,
            delay: cpu.delay,
        }
    }
    pub fn advance(&mut self) {
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        self.delay = false;
    }
    pub fn commit(&self, cpu: &mut Cpu) {
        cpu.pc = self.pc;
        cpu.next_pc = self.next_pc;
        cpu.delay = self.delay;
    }
}
