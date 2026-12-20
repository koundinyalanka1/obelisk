//! Repeating, read-only integer loops interrupted by short device grants.
//! These are transient scheduler hints. No instruction bytes or derived
//! register values survive an external change to the EE or its memory.
use crate::{Cpu, EeBus};

const PERIOD: usize = 32;
const WRITERS: usize = 4;

#[derive(Clone, Copy, Default)]
struct Phase {
    pc: u32,
    next: u32,
    delay: bool,
    advancing: u32,
    values: [u64; WRITERS],
}

/// The scheduler must discard this hint after any change to CPU state
/// (except interrupt lines), the address map or local memory. Device
/// registers used by LW are checked afresh on each grant.
#[derive(Default)]
pub struct WaitLoop {
    phases: [Phase; PERIOD],
    regs: [usize; WRITERS],
    samples: [(u32, u32); 2],
    count: usize,
    reads: usize,
    period: usize,
    phase: usize,
    attempts: u8,
    iteration: u64,
    limit: u64,
}

impl WaitLoop {
    pub fn clear(&mut self) {
        self.period = 0;
        self.attempts = 0;
    }

    /// Return zero when normal execution is required. Success spends
    /// exactly the grant, shortened only by an enabled Count interrupt.
    pub fn run(&mut self, cpu: &mut Cpu, bus: &mut impl EeBus, budget: u32) -> u32 {
        if self.period == 0 {
            // Probing on every short grant would punish straight-line code.
            self.attempts = self.attempts.wrapping_add(1);
            if self.attempts & 63 != 0 || budget > 16 || self.detect(cpu, bus).is_none() {
                return 0;
            }
        }
        if cpu.cop0.pending()
            || bus.yield_requested()
            || self.samples[..self.reads]
                .iter()
                .any(|&(p, v)| bus.burst_word(p) != Some(v))
        {
            self.clear();
            return 0;
        }
        let ticks = cpu.cop0.plain_budget(budget);
        let elapsed = self.phase as u64 + u64::from(ticks);
        if self.limit != 0 {
            self.iteration += elapsed / self.period as u64;
            if self.iteration > self.limit {
                self.clear();
                return 0;
            }
        }
        self.phase = (elapsed % self.period as u64) as usize;
        let state = self.phases[self.phase];
        cpu.pc = state.pc;
        cpu.next_pc = state.next;
        cpu.delay = state.delay;
        for i in 0..self.count {
            let r = self.regs[i];
            let delta = if state.advancing & (1 << r) != 0 {
                self.iteration
            } else {
                0
            };
            cpu.write(r, state.values[i] + delta);
        }
        cpu.cop0.tick(ticks);
        ticks
    }

    #[inline(never)]
    fn detect(&mut self, cpu: &Cpu, bus: &mut impl EeBus) -> Option<()> {
        let mut probe = cpu.clone();
        let mut words = [0; PERIOD];
        self.count = 0;
        self.reads = 0;
        for i in 0..PERIOD {
            let pc = probe.pc;
            let p = probe.translate_aligned(pc, false, 4).ok()?;
            if !bus.local_ram(p, 4) {
                return None;
            }
            let w = bus.plain(p)?;
            words[i] = w;
            let op = w >> 26;
            let rt = (w >> 16 & 31) as usize;
            // Only GPR writes to the low 64 bits, reads of local data
            // or sampled registers, and branches without a link.
            let dst = match op {
                0 if matches!(w & 63, 0|2..=4|6|7|10|11|20|22|23|33|35..=39|42|43|45|47|56|58..=60|62|63) => {
                    (w >> 11 & 31) as usize
                }
                2 | 4..=7 | 20..=23 => 0,
                9..=15 | 25 | 32 | 33 | 35..=37 | 39 => rt,
                _ => return None,
            };
            if dst != 0 && !self.regs[..self.count].contains(&dst) {
                *self.regs.get_mut(self.count)? = dst;
                for phase in &mut self.phases[..i] {
                    phase.values[self.count] = cpu.gpr[dst] as u64;
                }
                self.count += 1;
            }
            self.phases[i] = Phase {
                pc,
                next: probe.next_pc,
                delay: probe.delay,
                advancing: 0,
                values: self.regs.map(|r| probe.gpr[r] as u64),
            };
            probe.advance_pc();
            if op >= 32 {
                let base = probe.gpr[(w >> 21 & 31) as usize] as u32;
                let addr = base.wrapping_add_signed(w as i16 as i32);
                if op == 35 {
                    let p = probe.translate_aligned(addr, false, 4).ok()?;
                    if !bus.local_ram(p, 4) {
                        *self.samples.get_mut(self.reads)? = (p, bus.burst_word(p)?);
                        self.reads += 1;
                    }
                }
                probe.transfer::<true>(bus, op, rt, addr).ok()?;
            } else {
                probe.execute::<true>(bus, w, pc).ok()?;
            }
            if probe.pc == cpu.pc && probe.next_pc == cpu.next_pc && probe.delay == cpu.delay {
                self.limit = if probe.gpr == cpu.gpr {
                    0
                } else {
                    self.timeout(cpu, &probe, &words[..=i])?
                };
                self.iteration = 0;
                self.period = i + 1;
                self.phase = 0;
                return Some(());
            }
        }
        None
    }

    // Some device waits increment a timeout counter in a branch slot.
    // A register may either repeat exactly or equal its recorded value
    // plus the iteration number. Prove that relation through the loop,
    // stopping before a comparison changes or ADDIU could change sign.
    fn timeout(&mut self, cpu: &Cpu, end: &Cpu, words: &[u32]) -> Option<u64> {
        let regs = &self.regs[..self.count];
        let mut initial = 0u32;
        for &r in regs {
            if cpu.gpr[r] != end.gpr[r] {
                let value = cpu.gpr[r] as u64;
                if value >= i32::MAX as u64 || end.gpr[r] as u64 != value + 1 {
                    return None;
                }
                initial |= 1 << r;
            }
        }
        let mut live = initial;
        let mut limit = i32::MAX as u64;
        let mut guarded = false;
        for (&w, phase) in words.iter().zip(&mut self.phases) {
            phase.advancing = live;
            let value = |r: usize| {
                regs.iter()
                    .position(|&i| i == r)
                    .map_or(cpu.gpr[r] as u64, |i| phase.values[i])
            };
            let rs = (w >> 21 & 31) as usize;
            let rt = (w >> 16 & 31) as usize;
            let rd = (w >> 11 & 31) as usize;
            let a = live & (1 << rs) != 0;
            let b = live & (1 << rt) != 0;
            let (dst, changes) = match w >> 26 {
                0 if w & 63 == 45 && rt == 0 => (rd, a), // DADDU move
                0 if w & 63 == 43 && !a && b => {
                    // SLTU limit,counter stays false through equality.
                    let remaining = value(rs).checked_sub(value(rt))?;
                    limit = limit.min(remaining);
                    guarded = true;
                    (rd, false)
                }
                0 if !a && !b && !matches!(w & 63, 10 | 11) => (rd, false),
                4..=7 | 20..=23 if !a && !b => continue,
                9 if a && w as u16 == 1 => {
                    limit = limit.min((i32::MAX as u64 - 1).checked_sub(value(rs))?);
                    (rt, true)
                }
                9..=15 | 25 | 32 | 33 | 35..=37 | 39 if !a => (rt, false),
                _ => return None,
            };
            if dst != 0 {
                live = (live & !(1 << dst)) | (u32::from(changes) << dst);
            }
        }
        (guarded && live == initial && limit > 0).then_some(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Step;

    struct Bus {
        code: [u32; 8],
        data: u32,
        device: u32,
    }

    impl EeBus for Bus {
        fn local_ram(&self, a: u32, _: usize) -> bool {
            a < 36
        }
        fn plain(&self, a: u32) -> Option<u32> {
            self.code.get(a as usize / 4).copied()
        }
        fn burst_word(&self, a: u32) -> Option<u32> {
            (a == 64).then_some(self.device)
        }
        fn load(&mut self, a: u32, n: usize) -> Option<u128> {
            assert_eq!(n, 4);
            Some(u128::from(match a {
                32 => self.data,
                64 => self.device,
                _ => self.plain(a)?,
            }))
        }
        fn store(&mut self, _: u32, _: usize, _: u128) -> bool {
            panic!("a wait probe must have no side effects")
        }
    }

    fn polling() -> (Cpu, Bus) {
        let mut cpu = Cpu::new(0);
        let mut bus = Bus {
            code: [
                0x8c010020, // LW r1,32(r0)
                0x8c020040, // LW r2,64(r0)
                0x302100ff, // ANDI r1,r1,255
                0x1422fffc, // BNE r1,r2,loop
                0x2402ffff, // ADDIU r2,r0,-1
                0, 0, 0,
            ],
            data: 0x80000007,
            device: 0,
        };
        cpu.gpr[1] = 123 << 64;
        for _ in 0..5 {
            assert_eq!(cpu.step(&mut bus), Step::Retired);
        }
        (cpu, bus)
    }

    #[test]
    fn repeated_wait_matches_each_phase_and_enabled_count_deadline() {
        let (mut cpu, mut bus) = polling();
        for _ in 0..5 {
            for grant in [1, 2, 3, 7, 16, 255] {
                let mut wait = WaitLoop::default();
                let mut fast = cpu.clone();
                fast.cop0.regs[12] = 0x18001;
                fast.cop0.regs[9] = u32::MAX - 5;
                fast.cop0.regs[11] = 20;
                let mut scalar = fast.clone();
                wait.detect(&fast, &mut bus).unwrap();
                while !scalar.cop0.pending() {
                    let n = wait.run(&mut fast, &mut bus, grant);
                    assert!((1..=grant).contains(&n));
                    for _ in 0..n {
                        assert_eq!(scalar.step(&mut bus), Step::Retired);
                    }
                    assert!(scalar == fast);
                }
                assert_eq!(wait.run(&mut fast, &mut bus, grant), 0);
                assert_eq!(fast.cop0.regs[9], 20);
            }
            cpu.step(&mut bus);
        }
    }

    #[test]
    fn counted_wait_stops_before_timeout_device_change_and_signed_wrap() {
        let (mut cpu, mut bus) = polling();
        bus.code = [
            0x0062102b, // SLTU r2,r3,r2
            0x14400005, // BNE r2,r0,exit
            0x24210001, // ADDIU r1,r1,1
            0x8c020040, // LW r2,64(r0)
            0x30420004, // ANDI r2,r2,4
            0x1440fffa, // BNE r2,r0,loop
            0x0020102d, // DADDU r2,r1,r0
            0,
        ];
        for (start, limit) in [(0, 50), (0x7ffffff0, 0xffffffff)] {
            bus.device = 4;
            cpu.write(1, start);
            cpu.write(2, start);
            cpu.write(3, limit);
            for _ in 0..7 {
                for grant in [1, 2, 7, 8, 21] {
                    let mut wait = WaitLoop::default();
                    let mut fast = cpu.clone();
                    let mut slow = cpu.clone();
                    wait.detect(&fast, &mut bus).unwrap();
                    for _ in 0..512 {
                        let spent = wait.run(&mut fast, &mut bus, grant);
                        for _ in 0..spent {
                            assert_eq!(slow.step(&mut bus), Step::Retired);
                        }
                        assert!(fast == slow);
                        if spent == 0 {
                            break;
                        }
                    }
                    assert_eq!(wait.period, 0);
                    assert!(fast.gpr[1] as u64 <= limit.min(0x7fffffff) + 1);
                }
                cpu.step(&mut bus);
            }
            let mut wait = WaitLoop::default();
            wait.detect(&cpu, &mut bus).unwrap();
            assert_eq!(wait.run(&mut cpu, &mut bus, 7), 7);
            bus.device = 0;
            assert_eq!(wait.run(&mut cpu, &mut bus, 3), 0);
        }
    }

    #[test]
    fn wait_stops_on_device_change_and_rejects_writes_or_changing_state() {
        let (mut cpu, mut bus) = polling();
        let mut wait = WaitLoop::default();
        wait.detect(&cpu, &mut bus).unwrap();
        assert_eq!(wait.run(&mut cpu, &mut bus, 11), 11);
        let before = cpu.clone();
        bus.device = 7;
        assert_eq!(wait.run(&mut cpu, &mut bus, 2), 0);
        assert!(cpu == before);
        for op in [0xac010020, 0x24630001, 0x8c030044, 0x40034800, 0x8c010021] {
            let (cpu, mut bus) = polling();
            bus.code[2] = op;
            assert!(wait.detect(&cpu, &mut bus).is_none());
        }
    }
}
