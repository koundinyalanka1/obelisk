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
    // A hit only requests immediate re-detection. No stale instruction
    // or register values can be reused across a scalar dispatch.
    candidates: [Option<u32>; 16],
    watched: u64,
    #[cfg(feature = "ps2-metrics")]
    pub probes: u64,
    phases: [Phase; PERIOD],
    regs: [usize; WRITERS],
    samples: [(u32, u32); 2],
    count: usize,
    reads: usize,
    period: usize,
    phase: usize,
    pending_ticks: u64,
    attempts: u8,
    iteration: u64,
    // Remaining ticks to the first forbidden iteration, or zero for a fixed loop.
    limit: u64,
}

// Detection admits only low-half GPR writes, non-linking branches and
// read-only burst loads. Translation cache fills have no guest side effects.
// Keep the undo log alive through every fallible fetch, load and proof.
struct ProbeDelta<'a> {
    cpu: &'a mut Cpu,
    start: (u32, u32, bool),
    regs: [usize; WRITERS],
    saved: [u64; WRITERS],
    count: usize,
}
impl Drop for ProbeDelta<'_> {
    fn drop(&mut self) {
        (self.cpu.pc, self.cpu.next_pc, self.cpu.delay) = self.start;
        for i in 0..self.count {
            self.cpu.write(self.regs[i], self.saved[i]);
        }
    }
}

impl WaitLoop {
    /// A conservative physical page filter. A collision only costs a
    /// re-probe. Neither an instruction nor a naturally aligned load
    /// may straddle a page boundary.
    pub fn page_bit(p: u32) -> u64 {
        1 << Self::page_number(p)
    }
    pub(crate) fn page_number(p: u32) -> u32 {
        ((p >> 12) ^ (p >> 18) ^ (p >> 24)) & 63
    }
    pub fn invalidate_pages(&mut self, pages: u64) {
        if self.watched & pages != 0 {
            self.clear();
        }
    }
    /// Scheduling hint only. advance revalidates live polls and interrupts
    /// before spending any part of an extended grant.
    pub fn active(&self) -> bool {
        self.period != 0
    }
    pub fn clear(&mut self) {
        debug_assert_eq!(self.pending_ticks, 0);
        self.watched = 0;
        self.period = 0;
        self.attempts = 0;
    }

    /// A burst has just ended on a poll at `pc`. If that repeats, then most
    /// likely in a loop.
    pub fn expect(&mut self, pc: u32) {
        self.candidates[Self::slot(pc)] = Some(pc);
    }
    fn slot(pc: u32) -> usize {
        (pc >> 2 ^ pc >> 8) as usize & 15
    }

    /// Return zero when normal execution is required. Success spends
    /// exactly the grant, shortened only by an enabled Count interrupt.
    pub fn run(&mut self, cpu: &mut Cpu, bus: &mut impl EeBus, budget: u32) -> u32 {
        let spent = self.advance(cpu, bus, budget, false);
        self.sync(cpu);
        spent
    }

    /// Only CP0 is observable between these grants. The board must call
    /// sync before observing PC or registers, invalidation or leaving the
    /// scheduler. A failed proof synchronizes before normal execution.
    /// A divisible grant may end anywhere without moving another device.
    pub fn advance(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut impl EeBus,
        budget: u32,
        divisible: bool,
    ) -> u32 {
        if self.period == 0 {
            // Probing on every short grant would punish straight-line code.
            self.attempts = self.attempts.wrapping_add(1);
            let slot = Self::slot(cpu.pc);
            let known = self.candidates[slot] == Some(cpu.pc);
            if !known && (self.attempts & 63 != 0 || !divisible && budget > 128) {
                return 0;
            }
            if self.detect(cpu, bus).is_none() {
                self.candidates[slot] = None;
                self.watched = 0;
                return 0;
            }
            self.candidates[slot] = Some(cpu.pc);
        }
        if cpu.cop0.pending()
            || bus.yield_requested()
            || self.samples[..self.reads]
                .iter()
                .any(|&(p, v)| bus.wait_word(p) != Some(v))
        {
            self.sync(cpu);
            self.clear();
            return 0;
        }
        let mut ticks = cpu.cop0.plain_budget(budget);
        // Counted loops cannot cross the comparison that ends the wait.
        if self.limit != 0 {
            let room = self.limit - 1 - self.pending_ticks;
            if room == 0 || !divisible && u64::from(ticks) > room {
                self.sync(cpu);
                self.clear();
                return 0;
            }
            ticks = u64::from(ticks).min(room) as u32;
        }
        // Only now is it safe to run the devices first. The wait samples,
        // timeout and interrupt boundary have all been checked.
        let spent = bus.wait_grant(ticks, self.watched, &self.samples[..self.reads]);
        debug_assert!(spent <= ticks);
        self.pending_ticks += u64::from(spent);
        cpu.cop0.tick(spent);
        spent
    }

    /// Reconstruct the exact loop phase only when the EE is observable.
    pub fn sync(&mut self, cpu: &mut Cpu) {
        if self.pending_ticks == 0 {
            return;
        }
        let pending = core::mem::take(&mut self.pending_ticks);
        let elapsed = self.phase as u64 + pending;
        if self.limit != 0 {
            self.limit -= pending;
            self.iteration += elapsed / self.period as u64;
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
    }

    #[inline(never)]
    fn detect(&mut self, cpu: &mut Cpu, bus: &mut impl EeBus) -> Option<()> {
        let start = (cpu.pc, cpu.next_pc, cpu.delay);
        let mut delta = ProbeDelta {
            cpu,
            start,
            regs: [0; WRITERS],
            saved: [0; WRITERS],
            count: 0,
        };
        let probe = &mut *delta.cpu;
        #[cfg(feature = "ps2-metrics")]
        {
            self.probes += 1;
        }
        let mut words = [0; PERIOD];
        self.watched = 0;
        self.count = 0;
        self.reads = 0;
        for i in 0..PERIOD {
            let pc = probe.pc;
            let p = probe.translate_aligned(pc, false, 4).ok()?;
            if !bus.local_ram(p, 4) {
                return None;
            }
            self.watched |= Self::page_bit(p);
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
                delta.regs[self.count] = dst;
                delta.saved[self.count] = probe.gpr[dst] as u64;
                delta.count += 1;
                for phase in &mut self.phases[..i] {
                    phase.values[self.count] = delta.saved[self.count];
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
                let width = match op {
                    32 | 36 => 1,
                    33 | 37 => 2,
                    _ => 4,
                };
                let p = probe.translate_aligned(addr, false, width).ok()?;
                if bus.local_ram(p, width as usize) {
                    self.watched |= Self::page_bit(p);
                    probe.transfer::<true>(bus, op, rt, addr).ok()?;
                } else if op == 35 {
                    let word = bus.wait_word(p)?;
                    *self.samples.get_mut(self.reads)? = (p, word);
                    self.reads += 1;
                    probe.write(rt, crate::sx(word));
                } else {
                    return None;
                }
            } else {
                probe.execute::<true>(bus, w, pc).ok()?;
            }
            if (probe.pc, probe.next_pc, probe.delay) == start {
                self.limit =
                    if (0..self.count).all(|i| probe.gpr[self.regs[i]] as u64 == delta.saved[i]) {
                        0
                    } else {
                        (self.timeout(&delta.saved, probe, &words[..=i])? + 1) * (i + 1) as u64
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
    fn timeout(&mut self, saved: &[u64; WRITERS], end: &Cpu, words: &[u32]) -> Option<u64> {
        let regs = &self.regs[..self.count];
        let mut initial = 0u32;
        for (i, &r) in regs.iter().enumerate() {
            let value = saved[i];
            if value != end.gpr[r] as u64 {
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
                    .map_or(end.gpr[r] as u64, |i| phase.values[i])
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
        fn burst_word(&self, a: u32, _: u32) -> Option<u32> {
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
    fn probe_restores_all_registers_on_success_fault_or_writer_overflow() {
        assert!(core::mem::size_of::<ProbeDelta>() <= 128);
        for last in [0x24050055, 0x8c040021, 0xac010020, 0x40034800] {
            let (mut cpu, mut bus) = polling();
            let mut wait = WaitLoop::default();
            let before = cpu.clone();
            wait.detect(&mut cpu, &mut bus).unwrap();
            assert!(cpu == before);
            bus.code = [
                0x24010011, 0x24020022, 0x24030033, 0x24040044, last, 0, 0, 0,
            ];
            wait.clear();
            assert!(wait.detect(&mut cpu, &mut bus).is_none());
            assert!(cpu == before);
        }
    }

    #[test]
    fn cached_pc_revalidates_code_and_watched_dma_pages() {
        let (mut cpu, mut bus) = polling();
        let mut wait = WaitLoop {
            attempts: 63,
            ..Default::default()
        };
        assert_eq!(wait.run(&mut cpu, &mut bus, 5), 5);
        wait.invalidate_pages(WaitLoop::page_bit(4096));
        assert_ne!(wait.period, 0);
        wait.invalidate_pages(WaitLoop::page_bit(32));
        assert_eq!(wait.period, 0);
        assert_eq!(wait.run(&mut cpu, &mut bus, 5), 5);
        wait.clear();
        bus.code[2] = 0xac010020;
        let before = cpu.clone();
        assert_eq!(wait.run(&mut cpu, &mut bus, 5), 0);
        assert!(before == cpu);
    }

    #[test]
    fn deferred_phases_flush_at_observation_and_status_changes() {
        for n in 1..=15 {
            let (mut fast, mut bus) = polling();
            let mut scalar = fast.clone();
            let mut wait = WaitLoop::default();
            wait.detect(&mut fast, &mut bus).unwrap();
            for _ in 0..n {
                assert_eq!(wait.advance(&mut fast, &mut bus, 3, false), 3);
                for _ in 0..3 {
                    assert_eq!(scalar.step(&mut bus), Step::Retired);
                }
                assert_eq!(fast.cop0.regs[9], scalar.cop0.regs[9]);
            }
            if n % 2 == 0 {
                wait.sync(&mut fast);
            } else {
                bus.device = 7;
                assert_eq!(wait.advance(&mut fast, &mut bus, 2, false), 0);
            }
            assert!(fast == scalar);
        }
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
                wait.detect(&mut fast, &mut bus).unwrap();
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
                    wait.detect(&mut fast, &mut bus).unwrap();
                    let mut deferred = fast.clone();
                    let mut lazy = WaitLoop::default();
                    lazy.detect(&mut deferred, &mut bus).unwrap();
                    for turn in 0..512 {
                        let spent = wait.run(&mut fast, &mut bus, grant);
                        assert_eq!(lazy.advance(&mut deferred, &mut bus, grant, false), spent);
                        if turn % 13 == 0 {
                            lazy.sync(&mut deferred);
                            assert!(fast == deferred);
                        }
                        for _ in 0..spent {
                            assert_eq!(slow.step(&mut bus), Step::Retired);
                        }
                        assert!(fast == slow);
                        if spent == 0 {
                            break;
                        }
                    }
                    assert_eq!(wait.period, 0);
                    assert!(deferred == slow);
                    assert!(fast.gpr[1] as u64 <= limit.min(0x7fffffff) + 1);
                }
                cpu.step(&mut bus);
            }
            let mut wait = WaitLoop::default();
            wait.detect(&mut cpu, &mut bus).unwrap();
            assert_eq!(wait.run(&mut cpu, &mut bus, 7), 7);
            bus.device = 0;
            assert_eq!(wait.run(&mut cpu, &mut bus, 3), 0);
        }
    }

    #[test]
    fn wait_stops_on_device_change_and_rejects_writes_or_changing_state() {
        let (mut cpu, mut bus) = polling();
        let mut wait = WaitLoop::default();
        wait.detect(&mut cpu, &mut bus).unwrap();
        assert_eq!(wait.run(&mut cpu, &mut bus, 11), 11);
        let before = cpu.clone();
        bus.device = 7;
        assert_eq!(wait.run(&mut cpu, &mut bus, 2), 0);
        assert!(cpu == before);
        for op in [0xac010020, 0x24630001, 0x8c030044, 0x40034800, 0x8c010021] {
            let (mut cpu, mut bus) = polling();
            bus.code[2] = op;
            assert!(wait.detect(&mut cpu, &mut bus).is_none());
        }
    }
}
