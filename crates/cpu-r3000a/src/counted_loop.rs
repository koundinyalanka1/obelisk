//! Summarize short RAM loops between device deadlines. A varying value is the
//! initial counter plus a constant (modulo 2^32). All addresses must be fixed.
use crate::{Cpu, Load, PlainMemory};

#[derive(Clone, Copy)]
struct Value {
    bits: u32,
    varying: bool,
}

impl Value {
    fn fixed(bits: u32) -> Self {
        Self {
            bits,
            varying: false,
        }
    }
}

// Keep values packed so the proof can copy and compare the CPU register
// file directly. Bit n marks register n as dependent on the RAM counter.
struct Registers {
    bits: [u32; 32],
    varying: u32,
}

impl Registers {
    fn read(&self, index: usize) -> Value {
        Value {
            bits: self.bits[index],
            varying: self.varying & (1 << index) != 0,
        }
    }

    fn write(&mut self, index: usize, value: Value) {
        if index != 0 {
            self.bits[index] = value.bits;
            self.varying = (self.varying & !(1 << index)) | (u32::from(value.varying) << index);
        }
    }
}

impl Cpu {
    #[inline(never)]
    pub(super) fn counted_loop<const COUNT: bool>(
        &self,
        bus: &mut impl PlainMemory,
        budget: u32,
        first: u32,
        waits: &mut u32,
    ) -> Option<u32> {
        if self.pending != Load::default()
            || self.delay_slot.is_some()
            || self.next_pc != self.pc.wrapping_add(4)
            || self.isolated()
            || self.unsupported_data_mode()
        {
            return None;
        }
        debug_assert_eq!(first >> 26, 0x23);
        let address =
            self.regs[((first >> 21) & 31) as usize].wrapping_add_signed(i32::from(first as i16));
        self.check_data_address(address, 3, false).ok()?;
        let counter_id = bus.ram_word_id(address)?;
        let initial = u32::from_le_bytes(*bus.ram_word_mut(address)?);
        let mut counter = Value {
            bits: initial,
            varying: true,
        };
        let mut regs = Registers {
            bits: self.regs,
            varying: 0,
        };
        let mut pc = self.pc;
        let mut instructions = 0;
        let mut wait = 0;
        // First iteration at which an equality guard would change, for either
        // direction. One complete lap below establishes the actual direction.
        let (mut up, mut down) = (u32::MAX, u32::MAX);
        while instructions < 32 {
            let fetch = |bus: &_, pc| self.loop_instruction(bus, pc, counter_id);
            let word = fetch(bus, pc)?;
            let op = word >> 26;
            let rs = ((word >> 21) & 31) as usize;
            let rt = ((word >> 16) & 31) as usize;
            let a = regs.read(rs);
            let b = regs.read(rt);
            let imm = i32::from(word as i16);
            pc = pc.wrapping_add(4);
            instructions += 1;
            match op {
                0 if word == 0 => {}
                0 if matches!(word & 63, 0x2a | 0x2b) && !a.varying && !b.varying => {
                    let less = if word & 1 == 0 {
                        (a.bits as i32) < (b.bits as i32)
                    } else {
                        a.bits < b.bits
                    };
                    regs.write(((word >> 11) & 31) as usize, Value::fixed(u32::from(less)));
                }
                0x09 => {
                    regs.write(
                        rt,
                        Value {
                            bits: a.bits.wrapping_add_signed(imm),
                            ..a
                        },
                    );
                }
                0x0f => regs.write(rt, Value::fixed(word << 16)),
                0x23 | 0x2b if !a.varying => {
                    let addr = a.bits.wrapping_add_signed(imm);
                    self.check_data_address(addr, 3, op == 0x2b).ok()?;
                    let id = bus.ram_word_id(addr)?;
                    if op == 0x2b {
                        if id != counter_id {
                            return None;
                        }
                        // Also require this alias to support an ordinary RAM write.
                        bus.ram_word_mut(addr)?;
                        counter = b;
                    } else {
                        // Complete the load and its empty delay slot together.
                        if fetch(bus, pc)? != 0 {
                            return None;
                        }
                        pc = pc.wrapping_add(4);
                        instructions += 1;
                        wait += bus.load_wait(addr);
                        let bytes = bus.ram_word_mut(addr)?;
                        regs.write(
                            rt,
                            if id == counter_id {
                                counter
                            } else {
                                Value::fixed(u32::from_le_bytes(*bytes))
                            },
                        );
                    }
                }
                0x04 | 0x05 => {
                    if fetch(bus, pc)? != 0 {
                        return None;
                    }
                    let equal = a.bits == b.bits;
                    if a.varying != b.varying {
                        if equal {
                            return None;
                        }
                        let (varying, fixed) = if a.varying {
                            (a.bits, b.bits)
                        } else {
                            (b.bits, a.bits)
                        };
                        up = up.min(fixed.wrapping_sub(varying));
                        down = down.min(varying.wrapping_sub(fixed));
                    }
                    pc = if equal == (op == 4) {
                        pc.wrapping_add_signed(imm << 2)
                    } else {
                        pc.wrapping_add(4)
                    };
                    instructions += 1;
                }
                _ => return None,
            }
            if pc == self.pc {
                if !counter.varying || regs.varying != 0 || regs.bits != self.regs {
                    return None;
                }
                let delta = counter.bits.wrapping_sub(initial);
                let limit = match delta {
                    1 => up,
                    u32::MAX => down,
                    _ => return None,
                };
                let ticks = instructions + wait;
                let laps = limit.min(budget / ticks);
                if laps < 2 {
                    return None;
                }
                *bus.ram_word_mut(address)? =
                    initial.wrapping_add(delta.wrapping_mul(laps)).to_le_bytes();
                if COUNT {
                    *waits += wait * laps;
                }
                return Some(ticks * laps);
            }
        }
        None
    }

    fn loop_instruction(&self, bus: &impl PlainMemory, pc: u32, counter_id: usize) -> Option<u32> {
        self.check_address(pc, 3, false).ok()?;
        (bus.ram_word_id(pc)? != counter_id)
            .then(|| bus.instruction(pc))
            .flatten()
    }
}
