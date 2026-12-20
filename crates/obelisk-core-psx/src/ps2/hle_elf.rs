//! Direct-boot kernel calls. ROM0 uses normal CPU exception vectors instead.
//! This single-thread model allows one callback per interrupt source.
use super::{Board, Cpu};
use cpu_r5900::Step;

// Use an unmapped kernel address to stop a plain RAM instruction burst.
const INTERRUPT_RETURN: u32 = 0xfffffff0;

impl Board {
    /// Preserve the interrupted branch and delay slot exactly. The return
    /// vector is handled here, so no application RAM is reserved for a stub.
    pub(super) fn dispatch(&mut self, cpu: &mut Cpu, saved: &mut Option<Cpu>) -> bool {
        if saved.is_some() || !cpu.cop0.pending() {
            return false;
        }
        let status = self.dmac.reg(0xe010, None);
        let causes = [
            self.regs.stat & self.regs.mask,
            status & (status >> 16) & 0x7fff,
        ];
        for (bank, mask) in causes.into_iter().enumerate() {
            if cpu.cop0.regs[12] & (0x400 << bank) == 0 || mask == 0 {
                continue;
            }
            let cause = mask.trailing_zeros();
            let handler = self.regs.handlers[bank][cause as usize];
            if bank == 0 {
                self.regs.stat &= !(1 << cause);
            } else {
                self.dmac.reg(0xe010, Some(1 << cause));
            }
            if handler != 0 {
                *saved = Some(cpu.clone());
                let entered = cpu.step(self);
                debug_assert_eq!(entered, Step::Exception(0));
                cpu.pc = handler;
                cpu.next_pc = handler.wrapping_add(4);
                cpu.write(4, cause as u64);
                cpu.write(31, INTERRUPT_RETURN as u64);
            }
            return true;
        }
        false
    }

    pub(super) fn return_from_handler(cpu: &mut Cpu, saved: &mut Option<Cpu>) -> bool {
        if cpu.pc != INTERRUPT_RETURN {
            return false;
        }
        let Some(mut owner) = saved.take() else {
            return false;
        };
        owner.cop0.regs[9] = cpu.cop0.regs[9];
        owner.cop0.regs[13] |= cpu.cop0.regs[13] & 0x8000;
        *cpu = owner;
        true
    }
    pub(super) fn elf_syscall(&mut self, cpu: &mut Cpu) -> bool {
        if self.rom.is_some() {
            return false;
        }
        let [a, b, c] = [4, 5, 6].map(|r| cpu.gpr[r] as u32);
        let id = (cpu.gpr[3] as i32).unsigned_abs();
        let r = &mut self.regs;
        let result = match id {
            1 => {
                self.dmac = Default::default();
                self.dmac.reg(0xe000, Some(1));
                0
            }
            2 => {
                r.pal = b == 3;
                self.gs.display[2] = (a & 1 | ((c & 1) << 1)) as u64;
                0
            }
            4 | 0x23 | 0x24 => {
                r.exit = true;
                0
            }
            16..=19 if a < 16 => {
                r.handlers[(id as usize >> 1) & 1][a as usize] = if id & 1 == 0 { b } else { 0 };
                a + 1
            }
            20..=23 | 26..=29 if a < 16 => {
                let bit = 1 << a;
                let dmac = matches!(id, 22 | 23 | 28 | 29);
                let mask = if dmac {
                    self.dmac.reg(0xe010, None) >> 16
                } else {
                    r.mask
                };
                let change = (mask & bit != 0) == (id & 1 != 0);
                if change {
                    if dmac {
                        self.dmac.reg(0xe010, Some(bit << 16));
                    } else {
                        r.mask ^= bit
                    }
                }
                u32::from(change)
            }
            0x2f => 1,
            0x3c => {
                cpu.write(28, a as u64);
                if b == u32::MAX {
                    0x01fff000
                } else {
                    b.wrapping_add(c).wrapping_sub(16) & !15
                }
            }
            0x3d => {
                r.heap = if b == u32::MAX {
                    cpu.gpr[29] as u32
                } else {
                    a.wrapping_add(b)
                };
                r.heap
            }
            0x3e => r.heap,
            0x40 => {
                let Some(slot) = r.sema.iter().position(Option::is_none) else {
                    cpu.write(2, u64::MAX);
                    return true;
                };
                let Some(data) = self
                    .ram
                    .as_slice()
                    .get((a as usize & 0x1ffffff) + 8..)
                    .and_then(|p| p.get(..4))
                else {
                    return false;
                };
                r.sema[slot] = Some(u32::from_le_bytes(data.try_into().unwrap()));
                slot as u32 + 1
            }
            0x41..=0x46 if (1..=32).contains(&a) => {
                let sem = &mut r.sema[a as usize - 1];
                match (id, *sem) {
                    (0x41, Some(_)) => {
                        *sem = None;
                        if r.waiting == a {
                            r.waiting = 0;
                        }
                        0
                    }
                    (0x42 | 0x43, Some(n)) => {
                        if r.waiting == a {
                            r.waiting = 0;
                        } else {
                            *sem = Some(n.saturating_add(1));
                        }
                        a
                    }
                    (0x44, Some(0)) if r.waiting == 0 => {
                        r.waiting = a;
                        a
                    }
                    (_, Some(n)) if n > 0 => {
                        *sem = Some(n - 1);
                        a
                    }
                    _ => u32::MAX,
                }
            }
            0x64 | 0x68 => 0,
            0x70 => self.gs.imr as u32,
            0x71 => {
                self.gs.imr = a as u64;
                self.sample_gs_irq();
                0
            }
            _ => return false,
        };
        cpu.write(2, result as i32 as u64);
        true
    }
}

#[test]
fn vblank_handler_releases_a_waiter_and_preserves_context() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let mut cpu = Cpu::new(0x1000);
    cpu.cop0.regs[12] |= 0x10c01;
    let b = &mut m.board;
    for (nr, a, ptr) in [
        (0x10, 2, 0x2000),
        (0x14, 2, 0),
        (0x40, 0x3000, 0),
        (0x44, 1, 0),
    ] {
        cpu.write(3, nr);
        cpu.write(4, a);
        cpu.write(5, ptr);
        assert!(b.elf_syscall(&mut cpu));
    }
    assert_eq!(b.regs.waiting, 1);
    // iSignalSema(1) and return to the interrupted instruction.
    let words = [0x2403ffbdu32, 0x24040001, 12, 0x03e00008, 0];
    for (at, word) in b.ram.as_mut_slice()[0x2000..]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words)
    {
        *at = word.to_le_bytes();
    }
    b.regs.stat = 4;
    m.cpu = cpu.clone();
    m.run_budget(&mut (7 + u64::from(super::scheduler::IRQ_LATENCY)));
    assert!(m.interrupted.is_none());
    assert_eq!(m.board.regs.waiting, 0);
    assert_eq!(m.cpu.pc, 0x1000);
    assert_eq!(m.cpu.gpr, cpu.gpr);
    assert!(m.halt.is_none());
}
