//! Bursts of plain EE instructions. These touch nothing but registers and
//! local memory, so the devices can wait for the end of the burst. Every
//! word comes from memory when its turn comes, so code that anyone changes
//! needs no care. See `steps.rs` for the instructions.
use crate::steps::{CHAIN, EI, End, run, unshared};
use crate::vu::launches;
use crate::{Cpu, EeBus, sx};

#[cfg(test)]
mod tests;

enum Retirement {
    Continue,
    Retry,
    EndGrant,
}

// At a taken backward branch, a second visit with identical state proves
// that the same path will repeat until the next bus event, provided the
// body only read local memory and executed integer instructions. Stores,
// floating point and MMI discard the sample.
struct LoopState {
    pc: u32,
    gpr: [u128; 32],
    hi: u64,
    lo: u64,
    sa: u32,
    start: u32,
    visits: u32,
}

impl LoopState {
    fn check(sample: &mut Option<Self>, cpu: &Cpu, pc: u32, elapsed: u32, left: u32) -> u32 {
        let mut visits = 0;
        if let Some(prev) = sample
            && prev.pc == pc
        {
            if prev.hi == cpu.hi && prev.lo == cpu.lo && prev.sa == cpu.sa && prev.gpr == cpu.gpr {
                let period = elapsed - prev.start;
                return left / period * period;
            }
            // Most loops count something. Copy their state less and less
            // often, which still finds a period of any length.
            prev.visits += 1;
            visits = prev.visits;
            if !visits.is_power_of_two() {
                return 0;
            }
        }
        *sample = Some(Self {
            pc,
            gpr: cpu.gpr,
            hi: cpu.hi,
            lo: cpu.lo,
            sa: cpu.sa,
            start: elapsed,
            visits,
        });
        0
    }
}

impl Cpu {
    /// LW / optional ANDI and padding / BEQZ or BNEZ. The delay slot can
    /// set the sampled register to a constant, e.g. the mask for a later
    /// acknowledgement. No other register or device may change in the loop.
    /// `ahead` tells that the PC is at an ORI in front of the LW at `pc`.
    fn polling_loop(
        &mut self,
        bus: &impl EeBus,
        pc: u32,
        load: u32,
        ahead: bool,
        left: u32,
    ) -> Option<u32> {
        let base = (load >> 21 & 31) as usize;
        let rt = load >> 16 & 31;
        if rt == 0 || rt as usize == base {
            return None;
        }
        let second = bus.plain(pc + 4)?;
        let masked = second >> 16 == (12 << 10 | rt << 5 | rt);
        let mut period = if masked { 4 } else { 3 };
        let branch = loop {
            if period > left || (pc & 4095) + 4 * period > 4096 {
                return None;
            }
            let word = if period == 3 {
                second
            } else {
                bus.plain(pc + 4 * (period - 2))?
            };
            if word != 0 {
                break word;
            }
            if period >= 10 {
                return None;
            }
            period += 1;
        };
        if (branch & !(1 << 26)) >> 16 != (4 << 10 | rt << 5) {
            return None;
        }
        let slot = bus.plain(pc + 4 * (period - 1))?;
        if slot != 0 && slot >> 16 != (9 << 10 | rt) {
            return None;
        }
        let back = -(branch as i16 as i32) as u32;
        if back == period && pc & 4095 >= 4 && left > period {
            // Clang sometimes places the address ORI inside the loop.
            // Count it on the back edge only if it reproduces the current
            // base and its source survives both LW and the delay slot.
            let setup = bus.plain(pc - 4)?;
            let src = setup >> 21 & 31;
            if setup >> 26 != 13
                || (setup >> 16 & 31) as usize != base
                || src == rt
                || self.gpr[src as usize] as u64 | u64::from(setup as u16) != self.gpr[base] as u64
            {
                return None;
            }
            period += 1;
        } else if ahead || back != period - 1 {
            return None;
        }
        let addr = (self.gpr[base] as u32).wrapping_add_signed(load as i16 as i32);
        if addr & 3 != 0 {
            return None;
        }
        let value = bus.poll_word(self.cop0.cached(addr, false).ok()?)?;
        let result = if masked {
            u64::from(value & second & 65535)
        } else {
            sx(value)
        };
        if (result == 0) != (branch >> 26 == 4) {
            return None;
        }
        self.write(
            rt as usize,
            if slot == 0 {
                result
            } else {
                slot as i16 as i64 as u64
            },
        );
        Some(left / period * period)
    }

    /// Cycles for whole iterations of the wait loop at `pc`, whose effect
    /// on the registers has then happened. Zero if it does not repeat.
    #[inline(never)]
    fn skip_loop(&mut self, bus: &impl EeBus, pc: u32, a: u32, left: u32) -> u32 {
        let Some(first) = bus.plain(a) else {
            return 0;
        };
        if first >> 26 == 35 {
            return self.polling_loop(bus, a, first, false, left).unwrap_or(0);
        }
        let mut n = 0;
        let word = |n| {
            let inside = (a & 4095) + 4 * n < 4096 && n < 16;
            if inside { bus.plain(a + 4 * n) } else { None }
        };
        if first >> 26 == 13 {
            let load = word(1).filter(|w| w >> 26 == 35);
            return load
                .and_then(|w| self.polling_loop(bus, a + 4, w, true, left))
                .unwrap_or(0);
        }
        if first & 0xfc00ffff == 0x2400ffff {
            // ADDIU r,r,-1 / BNEZ r / NOP
            let r = first >> 16 & 31;
            let value = self.gpr[r as usize] as u64;
            if first >> 21 & 31 != r
                || !(2..=0x7fffffff).contains(&value)
                || word(1) != Some(0x1400fffe | r << 21)
                || word(2) != Some(0)
            {
                return 0;
            }
            let n = (value as u32 - 1).min(left / 3);
            self.write(r as usize, value - u64::from(n));
            return n * 3;
        }
        // Nothing but a branch to itself, as in the idle thread of the ROM0
        // kernel, where interrupts are on.
        let idle = |w| w == 0 || w == EI && self.cop0.regs[12] & 0x10000 != 0;
        let branch = loop {
            match word(n) {
                Some(w) if idle(w) => n += 1,
                Some(w) => break w,
                None => return 0,
            }
        };
        let at = pc.wrapping_add(4 * n + 4);
        let target = match branch >> 26 {
            2 => at & 0xf0000000 | branch << 2 & 0xfffffff,
            _ if branch >> 16 == 0x1000 => at.wrapping_add_signed((branch as i16 as i32) * 4),
            _ => return 0,
        };
        if target != pc || !word(n + 1).is_some_and(idle) {
            return 0;
        }
        left / (n + 2) * (n + 2)
    }

    /// Return the VU0 wait and whether the instruction retired. A
    /// device write may finish the current grant even with time left.
    #[inline(never)]
    fn single(
        &mut self,
        bus: &mut impl EeBus,
        w: u32,
        elapsed: u32,
        budget: u32,
    ) -> (u32, Retirement) {
        let op = w >> 26;
        let rs = (w >> 21 & 31) as usize;
        let rt = (w >> 16 & 31) as usize;
        let addr = (self.gpr[rs] as u32).wrapping_add_signed(w as i16 as i32);
        let mut waited = 0;
        let mut retired = Retirement::Continue;
        let done = match op {
            18 => {
                let launch = rs >= 16 && launches(w);
                match bus.vu0_at(elapsed, launch) {
                    Some(vu) if unshared(w) => {
                        if vu.interlocked(w) {
                            waited = bus.vu0_wait(w, budget - elapsed);
                        }
                        elapsed + waited < budget
                            && bus.vu0().is_some_and(|vu| self.cop2(vu, 0, w).is_ok())
                    }
                    _ => false,
                }
            }
            54 | 62 => {
                bus.vu0_at(elapsed, false).is_some()
                    && self.transfer::<true>(bus, op, rt, addr).is_ok()
            }
            26 | 27 | 34 | 38 | 42 | 44..=46 => self.merge::<true>(bus, op, rt, addr).is_ok(),
            30..=33 | 35..=37 | 39..=41 | 43 | 49 | 55 | 57 | 63 => {
                if self.transfer::<true>(bus, op, rt, addr).is_ok() {
                    true
                } else if op == 43 {
                    self.translate_aligned(addr, true, 4).is_ok_and(|p| {
                        let value = self.gpr[rt] as u32;
                        if bus.burst_store(p, value, elapsed) {
                            true
                        } else if elapsed == 0 && bus.solo_store(p, value) {
                            retired = Retirement::EndGrant;
                            true
                        } else {
                            false
                        }
                    })
                } else if op == 35
                    && let Ok(p) = self.translate_aligned(addr, false, 4)
                    && let Some(value) = bus.burst_word(p, elapsed)
                {
                    // A loop may only repeat if the next read is as good.
                    if bus.burst_word(p, budget).is_none() {
                        self.cop0.pages.impure = w;
                    }
                    self.write(rt, sx(value));
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        self.gpr[0] = 0;
        if matches!(op, 18 | 31 | 40..=46 | 49 | 54 | 57 | 62 | 63) {
            self.cop0.pages.impure = w;
        }
        (waited, if done { retired } else { Retirement::Retry })
    }

    /// The instruction at `pc` as `step` does it, `elapsed` cycles into the
    /// burst, of which COP0 has counted some. False if that needs the
    /// scheduler, because more than the CPU can change, or if a device can
    /// have changed what it reads.
    #[inline(never)]
    fn alone(&mut self, bus: &mut impl EeBus, w: u32, pc: u32, elapsed: u32, counted: u32) -> bool {
        let known = match (w >> 26, w >> 21 & 31) {
            // Cause shows the interrupt lines.
            (16, 0) => w >> 11 & 31 != 13 || bus.unseen(elapsed) & 3 == 0,
            _ if !bus.kernel() => false,
            (16, 8) => bus.unseen(elapsed) & 4 == 0,
            (0..=17 | 20..=25 | 28, _) => true,
            _ => false,
        };
        if known {
            self.cop0.tick(elapsed - counted);
            self.pc = pc;
            if !self.delay {
                self.next_pc = pc.wrapping_add(4);
            }
            self.finish(bus, Ok(w));
            self.cop0.pages.impure = w;
        }
        known
    }

    /// Retire plain instructions up to the budget, or until one needs
    /// `step`. Skip only complete iterations of a loop, and stop before a
    /// Count interrupt or a bus deadline.
    pub fn run_plain_until_scalar<B: EeBus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        self.run_burst::<B, false>(bus, budget, |_, _| {})
    }

    /// Visit each instruction with its physical address. The last one may
    /// be visited again at the next deadline. Skipped loop iterations cost
    /// guest cycles but require no visits.
    #[cfg(any(test, feature = "ps2-debug"))]
    pub fn run_observed<B: EeBus>(
        &mut self,
        bus: &mut B,
        budget: u32,
        visit: impl FnMut(u32, u32),
    ) -> u32 {
        self.run_burst::<B, true>(bus, budget, visit)
    }

    #[inline(never)]
    fn run_burst<B: EeBus, const VISIT: bool>(
        &mut self,
        bus: &mut B,
        mut budget: u32,
        mut visit: impl FnMut(u32, u32),
    ) -> u32 {
        if budget == 0 || !self.delay && self.next_pc != self.pc.wrapping_add(4) {
            return 0;
        }
        // The clock of COP0 only has to be right when something uses it.
        let mut counted = 0;
        if self.cop0.pending() {
            if !bus.kernel() {
                return 0;
            }
            self.finish(bus, Err(0));
            counted = 1;
        }
        let mut pc = self.pc;
        let mut left = budget - counted;
        self.cop0.pages.impure = 0;
        let mut sample = None;
        // Keep the current 4 KiB translation, including jumps within the
        // page, until the end of the burst or a change to COP0. Then no page
        // matches.
        const NONE: u32 = 1;
        let (mut page, mut offset, mut direct) = (NONE, 0, false);
        // A loop may start here, and maybe the burst has seen it before.
        let (mut start, mut again) = (!self.delay, false);
        while left != 0 && !bus.yield_requested() && pc & 3 == 0 {
            if pc & !4095 != page {
                if page == NONE {
                    let room = self.cop0.plain_budget(left);
                    budget -= left - room;
                    left = room;
                    self.cop0.space();
                    self.cop0.pages.guards = bus.guards();
                }
                let Ok(a) = self.cop0.cached(pc, false) else {
                    break;
                };
                if !bus.fetch_page(a) {
                    break;
                }
                (page, offset) = (pc & !4095, a.wrapping_sub(pc));
                direct = bus.has_code(a);
            }
            let a = pc.wrapping_add(offset);
            if start {
                let mut skip = self.skip_loop(bus, pc, a, left);
                if skip == 0 && again && left > 64 {
                    if core::mem::take(&mut self.cop0.pages.stale) {
                        sample = None;
                    }
                    skip = LoopState::check(&mut sample, self, pc, budget - left, left);
                }
                (start, again) = (false, false);
                if skip != 0 {
                    left -= skip;
                    continue;
                }
            }

            let Some(mut w) = bus.plain(a) else {
                break;
            };
            if VISIT {
                visit(a, w);
            }
            let end = if self.delay {
                // The chain has ended in front of a delay slot.
                run(self, bus, w, pc, pc.wrapping_add(4), offset)
            } else {
                let given = if VISIT || !direct { 1 } else { left.min(CHAIN) };
                let straight = given.min(1024 - (pc >> 2 & 1023));
                let stop = pc.wrapping_add(4 * straight);
                self.cop0.pages.stop = stop;
                self.cop0.pages.rest = given - straight;
                let end = run(self, bus, w, pc, stop, offset);
                pc = self.pc;
                let pages = &self.cop0.pages;
                left -= given - (pages.stop.wrapping_sub(pc) / 4 + pages.rest);
                if end == End::Back {
                    (start, again) = (true, true);
                    continue;
                }
                // A delay slot gets a turn of its own.
                if end == End::Stop || self.delay {
                    continue;
                }
                let Some(next) = bus.plain(pc.wrapping_add(offset)) else {
                    break;
                };
                w = next;
                end
            };
            if end == End::Alone {
                if !self.alone(bus, w, pc, budget - left, counted) {
                    break;
                }
                left -= 1;
                counted = budget - left;
                (pc, page) = (self.pc, NONE);
                // The bus has only watched the interrupt lines that the
                // burst started with.
                if self.cop0.pending() || self.cop0.enabled_lines() & bus.unseen(budget) != 0 {
                    break;
                }
                continue;
            }
            if end == End::Ask {
                let (waited, done) = self.single(bus, w, budget - left, budget);
                left -= waited;
                match done {
                    Retirement::Retry => break,
                    Retirement::Continue => {}
                    Retirement::EndGrant => {
                        // No earlier tick belongs to the new device state.
                        // Use the usual delay-slot and Count retirement below.
                        debug_assert_eq!(left, budget);
                        budget = 1;
                        left = 1;
                    }
                }
            }
            left -= 1;
            if self.delay {
                self.delay = false;
                start = self.next_pc <= pc;
                again = start;
                if self.cop0.pages.impure != 0 && start {
                    self.cop0.pages.impure = 0;
                    self.cop0.pages.stale = true;
                    again = false;
                }
                pc = self.next_pc;
            } else {
                pc = pc.wrapping_add(4);
            }
        }
        self.pc = pc;
        if !self.delay {
            self.next_pc = pc.wrapping_add(4);
        }
        let elapsed = budget - left;
        self.cop0.tick(elapsed - counted);
        elapsed
    }
}
