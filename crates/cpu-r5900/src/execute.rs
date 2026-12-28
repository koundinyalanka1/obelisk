use crate::steps::merged;
use crate::{Cpu, EeBus, sx};

impl crate::Cop0 {
    // EE Core User's Manual, table 3-1. BPC readback is available,
    // but matching and breakpoint exceptions are not implemented.
    #[inline]
    fn note_access(reg: usize, write: bool) {
        if matches!(reg, 7 | 17..=22 | 24 | 26..=27 | 31) {
            let kind = if write {
                "EE-COP0-write"
            } else {
                "EE-COP0-read"
            };
            emu_common::probe::gap(kind, reg as u32);
        }
    }

    #[inline]
    pub(crate) fn read_reg(&self, reg: usize) -> u32 {
        Self::note_access(reg, false);
        self.regs[reg]
    }
}

// PCR0 and PCR1 have different event tables. Only processor cycles
// are counted. Selector 16 means no event. Observe MTPS outside tick().
fn note_counters(pccr: u32) {
    if pccr >> 31 != 0 {
        for (kind, control) in [("EE-PCR0-event", pccr), ("EE-PCR1-event", pccr >> 10)] {
            let event = control >> 5 & 31;
            if control & 0x1e != 0 && !matches!(event, 1 | 16) {
                emu_common::probe::gap(kind, event);
            }
        }
    }
}

impl Cpu {
    fn branch(&mut self, take: bool, likely: bool, w: u32, pc: u32) {
        if !take && likely {
            self.pc = self.next_pc;
            self.next_pc = self.pc.wrapping_add(4)
        } else {
            self.delay = true;
            if take {
                // A branch can itself occupy a delay slot. Its PC and
                // the address of the next instruction can be unrelated.
                self.next_pc = pc
                    .wrapping_add(4)
                    .wrapping_add_signed((w as i16 as i32) * 4)
            }
        }
    }

    // The burst decoder has already handled memory, MMI and arithmetic
    // COP1 operations, and stopped before any instruction that can trap.
    // Specialize the remaining integer path without another bus dispatch.
    #[inline(always)]
    pub(crate) fn execute<const BURST: bool>(
        &mut self,
        bus: &mut impl EeBus,
        w: u32,
        pc: u32,
    ) -> Result<(), u8> {
        let op = w >> 26;
        let func = w & 63;
        let rs = (w >> 21 & 31) as usize;
        let rt = (w >> 16 & 31) as usize;
        let rd = (w >> 11 & 31) as usize;
        let sh = w >> 6 & 31;
        let a = self.gpr[rs] as u64;
        let b = self.gpr[rt] as u64;
        let (x, y) = (a as u32, b as u32);
        let (i, j) = (a as i64, b as i64);
        let imm = w as i16 as i64;
        let addr = x.wrapping_add(imm as u32);
        let link = sx(pc.wrapping_add(8));
        match op {
            0 => {
                let v = match func {
                    0 => sx(y << sh),
                    2 => sx(y >> sh),
                    3 => sx(((y as i32) >> sh) as u32),
                    4 => sx(y.wrapping_shl(x)),
                    6 => sx(y.wrapping_shr(x)),
                    7 => (y as i32).wrapping_shr(x) as u64,
                    8 | 9 => {
                        self.delay = true;
                        self.next_pc = x;
                        if func == 9 {
                            self.write(rd, link)
                        }
                        return Ok(());
                    }
                    10 | 11 => {
                        if (b == 0) == (func == 10) {
                            self.write(rd, a)
                        }
                        return Ok(());
                    }
                    12 if !BURST => return if bus.syscall(self) { Ok(()) } else { Err(8) },
                    13 => return Err(9),
                    15 => return Ok(()),
                    16 => self.hi,
                    18 => self.lo,
                    17 | 19 | 41 => {
                        match func {
                            17 => self.hi = a,
                            19 => self.lo = a,
                            _ => self.sa = (x & 15) * 8,
                        }
                        return Ok(());
                    }
                    20 => b.wrapping_shl(x),
                    22 => b.wrapping_shr(x),
                    23 => j.wrapping_shr(x) as u64,
                    24..=27 => {
                        self.multiply(func, x, y, rd, false);
                        return Ok(());
                    }
                    32 => (x as i32).checked_add(y as i32).ok_or(12)? as u64,
                    33 => sx(x.wrapping_add(y)),
                    34 => (x as i32).checked_sub(y as i32).ok_or(12)? as u64,
                    35 => sx(x.wrapping_sub(y)),
                    36 => a & b,
                    37 => a | b,
                    38 => a ^ b,
                    39 => !(a | b),
                    40 => u64::from(self.sa >> 3),
                    42 => u64::from(i < j),
                    43 => u64::from(a < b),
                    44 => i.checked_add(j).ok_or(12)? as u64,
                    45 => a.wrapping_add(b),
                    46 => i.checked_sub(j).ok_or(12)? as u64,
                    47 => a.wrapping_sub(b),
                    48..=52 | 54 => return trap(func & 7, a, b),
                    56 => b << sh,
                    58 => b >> sh,
                    59 => (j >> sh) as u64,
                    60 => b << (sh + 32),
                    62 => b >> (sh + 32),
                    63 => (j >> (sh + 32)) as u64,
                    _ => return Err(10),
                };
                self.write(rd, v)
            }
            1 => match rt {
                0..=3 | 16..=19 => {
                    if rt & 16 != 0 {
                        self.write(31, link)
                    }
                    self.branch((i < 0) == (rt & 1 == 0), rt & 2 != 0, w, pc)
                }
                8..=12 | 14 => return trap(rt as u32 & 7, a, imm as u64),
                24 => self.sa = ((x ^ w) & 15) * 8,
                25 => self.sa = ((x ^ w) & 7) * 16,
                _ => return Err(10),
            },
            2 | 3 => {
                if op == 3 {
                    self.write(31, link)
                }
                self.delay = true;
                self.next_pc = (pc.wrapping_add(4) & 0xf0000000) | (w & 0x3ffffff) << 2
            }
            4..=7 | 20..=23 => self.branch(
                match op & 3 {
                    0 => a == b,
                    1 => a != b,
                    2 => i <= 0,
                    _ => i > 0,
                },
                op >= 20,
                w,
                pc,
            ),
            8..=15 | 24 | 25 => self.write(
                rt,
                match op {
                    8 => (x as i32).checked_add(imm as i32).ok_or(12)? as u64,
                    9 => sx(addr),
                    10 => u64::from(i < imm),
                    11 => u64::from(a < imm as u64),
                    12 => a & (w as u16 as u64),
                    13 => a | (w as u16 as u64),
                    14 => a ^ (w as u16 as u64),
                    15 => sx(w << 16),
                    24 => i.checked_add(imm).ok_or(12)? as u64,
                    _ => a.wrapping_add(imm as u64),
                },
            ),
            16 if !BURST => match rs {
                // The debug registers share rd 24. The ordinary MFC0
                // and MTC0 paths below handle BPC (selector zero).
                0 | 4 if rd == 24 && w & 0x7ff != 0 => {
                    let select = w & 0x7ff;
                    if (2..=7).contains(&select) {
                        let index = (select - 2) as usize;
                        if rs == 0 {
                            self.write(rt, sx(self.cop0.breakpoint[index]));
                        } else {
                            self.cop0.breakpoint[index] = y;
                        }
                    } else if rs == 0 {
                        emu_common::probe::gap("EE-debug-read", select);
                        self.write(rt, 0);
                    } else {
                        emu_common::probe::gap("EE-debug-write", select);
                    }
                }
                // MFPC/MTPC use the low selector bit for the counter.
                // MFPS aliases PCCR for all selectors. MTPS only writes
                // selector zero, with two nine-bit fields and CTE.
                0 if rd == 25 && w & 1 != 0 => {
                    self.write(rt, sx(self.cop0.pcr[(w >> 1 & 1) as usize]))
                }
                4 if rd == 25 && w & 1 != 0 => self.cop0.pcr[(w >> 1 & 1) as usize] = y,
                0 => self.write(rt, sx(self.cop0.read_reg(rd))),
                4 => {
                    crate::Cop0::note_access(rd, true);
                    let r = &mut self.cop0.regs;
                    match rd {
                        15 => (),
                        25 => {
                            if w & 0x7ff == 0 {
                                r[25] = y & 0x800f_fbfe;
                                note_counters(r[25]);
                            }
                        }
                        13 => r[13] = (r[13] & !0x300) | (y & 0x300),
                        11 => {
                            r[13] &= !0x8000;
                            r[11] = y
                        }
                        _ => r[rd] = y,
                    }
                }
                8 => self.branch(bus.condition() == (rt & 1 != 0), rt & 2 != 0, w, pc),
                16 => {
                    if let Some(dest) = self.cop0.control(func)? {
                        self.pc = dest;
                        self.next_pc = dest.wrapping_add(4)
                    }
                }
                _ => return Err(10),
            },
            17 => match rs {
                0 => self.write(rt, sx(self.fpr[rd])),
                2 => self.write(rt, sx(self.read_fcr(rd))),
                4 => self.fpr[rd] = y,
                6 => self.write_fcr(rd, y),
                8 => {
                    let taken = (self.fcsr >> 23 & 1) as usize == rt & 1;
                    let likely = rt & 2 != 0;
                    // The EE branchdelay comparison distinguishes ordinary
                    // BC1 from BC1L. Model a taken ordinary BC1 as replacing
                    // a pending redirect, leaving its own sequential slot.
                    // In straight-line code the PC already points there.
                    if taken && !likely {
                        self.pc = pc.wrapping_add(4);
                    }
                    self.branch(taken, likely, w, pc);
                }
                16 | 20 if !BURST => self.floating(w)?,
                _ => return Err(10),
            },
            47 | 51 => (), // CACHE, PREF
            _ if BURST => return Err(10),
            18 => {
                if bus.vu0().is_none() {
                    return Err(11);
                }
                match (rs, rd) {
                    (8, _) => self.branch(bus.vu1_busy() == (rt & 1 != 0), rt & 2 != 0, w, pc),
                    (2, 31) => self.write(rt, u64::from(bus.vu1_entry())),
                    (6, 31) => bus.start_vu1(y as u16),
                    (6, 28) => {
                        bus.write_vu1_fbrst(y >> 8);
                        bus.vu0().ok_or(11)?.set_control(28, y);
                    }
                    (2, 28 | 29) => {
                        let other = bus.vu1_control(rd) << 8;
                        self.cop2(bus.vu0().ok_or(11)?, other, w)?;
                    }
                    _ => self.cop2(bus.vu0().ok_or(11)?, 0, w)?,
                }
            }
            28 => self.mmi(w)?,
            26 | 27 | 34 | 38 | 42 | 44..=46 => self.merge::<false>(bus, op, rt, addr)?,
            30..=33 | 35..=37 | 39..=41 | 43 | 49 | 54 | 55 | 57 | 62 | 63 => {
                self.transfer::<false>(bus, op, rt, addr)?
            }
            _ => return Err(10),
        }
        Ok(())
    }

    // Only a scalar step can sample the VU1 byte of a shared control.
    pub(crate) fn cop2(&mut self, vu: &mut crate::Vu0, other: u32, w: u32) -> Result<(), u8> {
        let rt = (w >> 16 & 31) as usize;
        let rd = (w >> 11 & 31) as usize;
        match w >> 21 & 31 {
            1 => self.gpr[rt] = vu.vector(rd),
            2 => {
                // The random number generator keeps an implicit exponent
                // internally. CFC2 exposes only its 23-bit shift register.
                let mask = if rd == 20 { 0x007f_ffff } else { u32::MAX };
                self.write(rt, sx(vu.control(rd) & mask | other))
            }
            5 => vu.set_vector(rd, self.gpr[rt]),
            6 => {
                let mut value = self.gpr[rt] as u32;
                if rd == 16 {
                    // CTC2 writes the sticky flags, not the current results.
                    value = vu.control(rd) & 0x3f | value & 0xfc0;
                }
                vu.set_control(rd, value)
            }
            16..=31 => vu.macro_op(w)?,
            _ => return Err(10),
        }
        Ok(())
    }

    // Left and right transfers merge bytes with a register or memory.
    // Establish local read and write permission before a read-modify-write.
    pub(crate) fn merge<const BURST: bool>(
        &mut self,
        bus: &mut impl EeBus,
        op: u32,
        rt: usize,
        addr: u32,
    ) -> Result<(), u8> {
        let n = if matches!(op, 26 | 27 | 44 | 45) {
            8
        } else {
            4
        };
        let aligned = addr & !(n - 1);
        let p = if BURST {
            let p = self.translate_aligned(aligned, op >= 40, n)?;
            if !(if op >= 40 {
                bus.local_store(p, n as usize)
            } else {
                bus.local_ram(p, n as usize)
            }) {
                return Err(7);
            }
            p
        } else {
            self.address(aligned, op >= 40, n)?
        };
        let memory = bus.load(p, n as usize).ok_or(7)? as u64;
        let value = merged(op, addr, self.gpr[rt] as u64, memory);
        if op < 40 {
            self.write(rt, value);
        } else if !bus.store(p, n as usize, u128::from(value)) {
            return Err(7);
        }
        Ok(())
    }

    // For a burst, leave alignment faults, TLB misses and device accesses
    // completely untouched. The scheduler will retry them with step().
    #[inline(always)]
    pub(crate) fn transfer<const BURST: bool>(
        &mut self,
        bus: &mut impl EeBus,
        op: u32,
        rt: usize,
        addr: u32,
    ) -> Result<(), u8> {
        let n = match op {
            32 | 36 | 40 => 1,
            33 | 37 | 41 => 2,
            30 | 31 | 54 | 62 => 16,
            55 | 63 => 8,
            _ => 4,
        };
        let store = matches!(op, 31 | 40 | 41 | 43 | 57 | 62 | 63);
        let addr = if matches!(op, 30 | 31) {
            addr & !15
        } else {
            addr
        };
        let p = if BURST {
            let p = self.translate_aligned(addr, store, n)?;
            if !(if store {
                bus.local_store(p, n as usize)
            } else {
                bus.local_ram(p, n as usize)
            }) {
                return Err(7);
            }
            p
        } else {
            self.address(addr, store, n)?
        };
        // Cop0::cached already tags its 4 KiB pages by ASID and permission.
        // Borrow by offset only after local_ram checks the live DMA window.
        if BURST
            && matches!(op, 32 | 33 | 35..=37 | 39..=41 | 43 | 49 | 55 | 57 | 63)
            && let Some(page) = bus.local_page((p & !4095) as usize)
        {
            let offset = (p & 4095) as usize;
            let bytes = &mut page[offset..];
            match op {
                32 => self.write(rt, bytes[0] as i8 as u64),
                33 => self.write(rt, i16::from_le_bytes(*bytes.first_chunk().unwrap()) as u64),
                36 => self.write(rt, u64::from(bytes[0])),
                37 => self.write(
                    rt,
                    u64::from(u16::from_le_bytes(*bytes.first_chunk().unwrap())),
                ),
                39 => self.write(
                    rt,
                    u64::from(u32::from_le_bytes(*bytes.first_chunk().unwrap())),
                ),
                40 => bytes[0] = self.gpr[rt] as u8,
                41 => bytes[..2].copy_from_slice(&(self.gpr[rt] as u16).to_le_bytes()),
                35 => self.write(rt, sx(u32::from_le_bytes(*bytes.first_chunk().unwrap()))),
                49 => self.fpr[rt] = u32::from_le_bytes(*bytes.first_chunk().unwrap()),
                57 => bytes[..4].copy_from_slice(&self.fpr[rt].to_le_bytes()),
                55 => self.write(rt, u64::from_le_bytes(*bytes.first_chunk().unwrap())),
                43 => bytes[..4].copy_from_slice(&(self.gpr[rt] as u32).to_le_bytes()),
                _ => bytes[..8].copy_from_slice(&(self.gpr[rt] as u64).to_le_bytes()),
            }
            return Ok(());
        }
        if store {
            let val = match op {
                57 => self.fpr[rt] as u128,
                62 => bus.vu0().ok_or(11)?.vector(rt),
                _ => self.gpr[rt],
            };
            if !bus.store(p, n as usize, val) {
                return Err(7);
            }
        } else {
            let value = bus.load(p, n as usize).ok_or(7)?;
            match op {
                30 if rt != 0 => self.gpr[rt] = value,
                49 => self.fpr[rt] = value as u32,
                54 => bus.vu0().ok_or(11)?.set_vector(rt, value),
                _ => self.write(
                    rt,
                    match op {
                        32 => value as i8 as u64,
                        33 => value as i16 as u64,
                        35 => sx(value as u32),
                        _ => value as u64,
                    },
                ),
            }
        }
        Ok(())
    }
}

pub(crate) fn trap(op: u32, a: u64, b: u64) -> Result<(), u8> {
    if match op {
        0 => (a as i64) >= (b as i64),
        1 => a >= b,
        2 => (a as i64) < (b as i64),
        3 => a < b,
        4 => a == b,
        _ => a != b,
    } {
        Err(13)
    } else {
        Ok(())
    }
}
