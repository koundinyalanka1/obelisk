//! Cached-instruction GTE interlocks in guest system ticks, not host time.
//! CPU transfers land three ticks after the data is available. Reads and subsequent commands
//! wait for the command, not the transfer queue. Ordinary CPU/DMA clocks can
//! therefore cover a wait. LWC2 includes the CPU bus wait.

use super::{FLAG, Gte, flags};
use cpu_r3000a::{Bus, BusFault, Cop2, Cpu, Step, Width};

#[cfg(test)]
mod tests;

const WRITE_DELAY: usize = 3;
const NEVER: u64 = u64::MAX;

#[derive(Clone, Copy, Default)]
struct Transfer {
    at: u64,
    value: u32,
    reg: u8, // data 0..31; control 32..63
}

enum Calculation {
    Idle,
    Command {
        word: u32,
        start: u64,
        pending_outputs: u64,
    },
    Square {
        word: u32,
        lane: usize,
        input: i64,
    },
}

pub(crate) struct GtePort {
    regs: Gte,
    now: u64,
    ready: u64,
    next: u64,
    stage: u64,
    calc: Calculation,
    writes: [Transfer; WRITE_DELAY],
    head: usize,
    len: usize,
    retry: Option<u32>,
    // Sparse operand latches: only save a slot when a CPU write would change
    // it after the command sampled it. Never clone the register file at issue,
    // on a scheduler tick, or for an individual register access.
    saved: [u32; 64],
    valid: u64,
}

impl Default for GtePort {
    fn default() -> Self {
        Self {
            regs: Gte::default(),
            now: 0,
            ready: 0,
            next: NEVER,
            stage: NEVER,
            calc: Calculation::Idle,
            writes: [Transfer::default(); WRITE_DELAY],
            head: 0,
            len: 0,
            retry: None,
            saved: [0; 64],
            valid: 0,
        }
    }
}

// Extra wait for a read immediately following the command, NOT including
// either instruction's own tick. Nearest integer to the cached CMD arm of
// https://psx.wiki/tests/gte-timing/ (e.g. RTPS 14.93, NCDT 43.93).
fn wait_ticks(word: u32) -> u8 {
    match word & 63 {
        0x01 => 15,                     // RTPS
        0x30 => 23,                     // RTPT
        0x06 | 0x10..=0x12 | 0x29 => 8, // NCLIP, DPCS, INTPL, MVMVA, DCPL
        0x0c | 0x2e => 6,               // OP, AVSZ4
        0x13 => 19,                     // NCDS
        0x14 => 13,                     // CDP
        0x16 => 44,                     // NCDT
        0x1b | 0x2a => 17,              // NCCS, DPCT
        0x1c => 11,                     // CC
        0x1e => 14,                     // NCS
        0x20 => 30,                     // NCT
        0x28 | 0x2d | 0x3d | 0x3e => 5, // SQR, AVSZ3, GPF, GPL
        0x3f => 39,                     // NCCT
        _ => 0,
    }
}

// Last tick at which a transfer can feed this operand, relative to issue.
// The cached GTL/GTI/GTA/GTZ rows in https://psx.wiki/tests/cpu-load-pairs/
// constrain *observed outputs*, not every internal MAC stage. Where the
// capture brackets a cutoff, use the earliest tick consistent with it:
// e.g. RTPT VZ2 accepts a write 2 NOPs after, rejects 6 NOPs after.
// Unmeasured operands default to issue. Different uses of the same input in
// a long command are not independently phased. SQR lanes are handled below.
fn sample_tick(word: u32, reg: u8) -> u8 {
    match (word & 63, reg) {
        (0x10 | 0x29, 6) => 1, // DPCS / DCPL: RGBC
        (0x01 | 0x30, 1) => 2, // RTPS / RTPT: VZ0
        (0x30, 3) => 4,        // RTPT: middle depth between the VZ0 and VZ2 stages
        (0x30, 4) => 4,        // RTPT: VXY2
        (0x30, 5) => 6,        // RTPT: VZ2
        (0x12, 1 | 3 | 5) if u32::from(reg / 2) == (word >> 15) & 3 => 5, // MVMVA: selected VZ
        // MVMVA with the IR vector reads Y and Z later than X. Cached
        // captures accept IR2 immediately before issue and IR3 through
        // one NOP after issue. IR1 retains the issue-time sample.
        (0x12, 10) if (word >> 15) & 3 == 3 => 2,
        (0x12, 11) if (word >> 15) & 3 == 3 => 5,
        (0x1e, 1) => 4,      // NCS: VZ0
        (0x20, 5) => 12,     // NCT: VZ2
        (0x1b, 6) => 12,     // NCCS: RGBC
        (0x0c, 9..=11) => 2, // OP vector; the console MAC2 sweep observes IR1/IR3
        // The scalar multiplier takes one component per tick for GPF and GPL.
        (0x3d | 0x3e, 9..=11) => reg - 9,
        (0x2e, 16) => 2, // AVSZ4: SZ0
        _ => 0,
    }
}

// The immediate reference commits these architectural slots, even if a
// result happens to equal the old value. Derived registers have no slot.
fn outputs(word: u32) -> u64 {
    let data: u32 = match word & 63 {
        0x01 | 0x30 => (0x7f << 8) | (0xf << 16) | (0xf << 24),
        0x06 => 1 << 24,
        0x2d | 0x2e => (1 << 7) | (1 << 24),
        0x0c | 0x12 | 0x28 => (7 << 9) | (7 << 25),
        _ => (7 << 9) | (7 << 20) | (7 << 25),
    };
    (1 << 63) | u64::from(data) // control FLAG
}

fn slot(regs: &mut Gte, reg: u8) -> &mut u32 {
    if reg < 32 {
        &mut regs.data[usize::from(reg)]
    } else {
        &mut regs.ctrl[usize::from(reg - 32)]
    }
}

// Only used for a held instruction. Its fetch already succeeded before the
// interlock; a frontend can edit exposed RAM between two field callbacks.
// The *data* access, including an MMIO side effect or bus fault, happens on
// the real bus only when the hold is over.
struct Fetched<'a, B> {
    word: u32,
    bus: &'a mut B,
}

impl<B: Bus> Bus for Fetched<'_, B> {
    fn fetch32(&mut self, _: u32) -> Result<u32, BusFault> {
        Ok(self.word)
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        self.bus.read(addr, width)
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        self.bus.write(addr, width, value)
    }

    fn write_masked32(&mut self, addr: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        self.bus.write_masked32(addr, value, lanes)
    }
}

impl GtePort {
    fn enqueue(&mut self, reg: u8, value: u32, wait: u32) {
        // A memory wait also delays the next CPU issue, so at most one
        // transfer enters the three-stage pipeline per tick, in order.
        debug_assert!(self.len < WRITE_DELAY);
        let at = self.now + u64::from(wait) + WRITE_DELAY as u64;
        self.writes[(self.head + self.len) % WRITE_DELAY] = Transfer { at, reg, value };
        self.len += 1;
        self.next = self.next.min(at);
    }

    fn transfer(&mut self, w: Transfer) {
        if let Calculation::Command {
            word,
            start,
            ref mut pending_outputs,
        } = self.calc
        {
            let age = w.at - start;
            let mut save = |reg: u8| {
                let bit = 1u64 << reg;
                // A pipelined DCPL loop loads the next vertex's IR1, IR2 and
                // IR3 while the previous RGB is still in flight. At ages
                // 7, 8 and 9 respectively these writes survive completion.
                if word & 63 == 0x29 && (9..=11).contains(&reg) && age >= 7 + u64::from(reg - 9) {
                    *pending_outputs &= !bit;
                }
                if self.valid & bit == 0 && age > u64::from(sample_tick(word, reg)) {
                    self.saved[usize::from(reg)] = *slot(&mut self.regs, reg);
                    self.valid |= bit;
                }
            };
            // Track the storage actually changed by aliases/FIFO pushes.
            match w.reg {
                15 => (12..=14).for_each(save),
                28 => (9..=11).for_each(save),
                29 | 31 => {}
                30 => (30..=31).for_each(save),
                reg => save(reg),
            }
        }
        if w.reg < 32 {
            self.regs.write_data(w.reg, w.value);
        } else {
            self.regs.write_control(w.reg - 32, w.value);
        }
    }

    fn swap_latches(&mut self, mut mask: u64) {
        while mask != 0 {
            let reg = mask.trailing_zeros() as u8;
            core::mem::swap(slot(&mut self.regs, reg), &mut self.saved[usize::from(reg)]);
            mask &= mask - 1;
        }
    }

    fn finish_stage(&mut self, at: u64) {
        self.stage = NEVER;
        match core::mem::replace(&mut self.calc, Calculation::Idle) {
            Calculation::Command {
                word,
                pending_outputs,
                ..
            } => {
                let captured = core::mem::take(&mut self.valid);
                self.swap_latches(captured);
                let supported = self.regs.command(word);
                debug_assert!(supported);
                // Restore CPU writes to input slots and completed output lanes.
                self.swap_latches(captured & !pending_outputs);
            }
            Calculation::Square { word, lane, input } => {
                self.regs.set_mac_ir(
                    lane,
                    input * input,
                    ((word >> 19) & 1) * 12,
                    word & 0x400 != 0,
                );
                if lane == 2 {
                    self.regs.ctrl[FLAG] = flags(self.regs.ctrl[FLAG]);
                } else {
                    self.start_square_lane(word, lane + 1, at);
                }
            }
            Calculation::Idle => unreachable!(),
        }
    }

    fn start_square_lane(&mut self, word: u32, lane: usize, at: u64) {
        // Consecutive lanes sample at +0/+1/+2, write back one tick later.
        // A transfer landing on the writeback tick precedes that writeback.
        // This distinguishes IR1 from MAC1 in the zero-gap GSD case, and
        // IR1 from IR2 in the separate cached GTI MAC2 gap sweep.
        let input = i64::from(self.regs.data[9 + lane] as i16);
        self.calc = Calculation::Square { word, lane, input };
        self.stage = at + 1;
    }

    pub(crate) fn advance(&mut self, elapsed: u32) {
        self.now += u64::from(elapsed);
        while self.next <= self.now {
            let at = self.next;
            if self.len != 0 && self.writes[self.head].at == at {
                let w = self.writes[self.head];
                self.head = (self.head + 1) % WRITE_DELAY;
                self.len -= 1;
                self.transfer(w);
            }
            if self.stage == at {
                self.finish_stage(at);
            }
            self.next = if self.len == 0 {
                self.stage
            } else {
                self.stage.min(self.writes[self.head].at)
            };
        }
    }

    pub(crate) fn resume(&mut self, cpu: &mut Cpu, bus: &mut impl Bus) -> Option<Step> {
        let word = self.retry.take()?;
        debug_assert!(self.now >= self.ready);
        Some(cpu.step_with_cop2(&mut Fetched { word, bus }, self))
    }

    pub(crate) fn requested_wait(&self) -> u32 {
        if self.retry.is_some() {
            // Set only by a *currently* interlocked CPU access.
            (self.ready - self.now) as u32
        } else {
            0
        }
    }

    pub(crate) fn retry_pending(&self) -> bool {
        self.retry.is_some()
    }
}

impl cpu_r3000a::TimedCop2 for GtePort {
    fn advance(&mut self, ticks: u32) {
        GtePort::advance(self, ticks);
    }

    fn busy(&self) -> bool {
        self.now < self.ready
    }

    fn interlock_ticks(&self, word: u32) -> Option<u32> {
        let command = word & 0xfe00_0000 == 0x4a00_0000;
        if self.retry.is_some() || (command && wait_ticks(word) == 0) {
            return None;
        }
        u32::try_from(self.ready.checked_sub(self.now)?).ok()
    }
}

impl Cop2 for GtePort {
    fn ready_for_read(&mut self, instruction: u32) -> bool {
        self.retry = (self.now < self.ready).then_some(instruction);
        self.retry.is_none()
    }

    fn read_data(&self, index: u8) -> u32 {
        self.regs.read_data(index)
    }

    fn write_data(&mut self, index: u8, value: u32) {
        self.enqueue(index, value, 0);
    }

    fn load_data(&mut self, index: u8, value: u32, wait: u32) {
        self.enqueue(index, value, wait);
    }

    fn read_control(&self, index: u8) -> u32 {
        self.regs.read_control(index)
    }

    fn write_control(&mut self, index: u8, value: u32) {
        self.enqueue(32 + index, value, 0);
    }

    fn command(&mut self, word: u32) -> bool {
        let wait = wait_ticks(word);
        if wait == 0 || !self.ready_for_read(0x4a00_0000 | word) {
            return false;
        }
        self.ready = self.now + 1 + u64::from(wait);
        if word & 63 == 0x28 {
            self.regs.ctrl[FLAG] = 0;
            self.start_square_lane(word, 0, self.now);
        } else {
            self.calc = Calculation::Command {
                word,
                start: self.now,
                pending_outputs: outputs(word),
            };
            self.stage = self.ready;
        }
        self.next = self.next.min(self.stage);
        true
    }
}

emu_common::state_fields!(Transfer, at, value, reg ; |s| s.reg < 64);

emu_common::state_fields!(
    GtePort,
    regs, now, ready, next, stage, calc, writes, head, len, retry, saved, valid; |s| s.valid_state()
);

impl GtePort {
    fn valid_state(&self) -> bool {
        self.head < WRITE_DELAY
            && self.len <= WRITE_DELAY
            && self.now < u64::MAX / 2
            && self.next
                == self.stage.min(if self.len == 0 {
                    NEVER
                } else {
                    self.writes[self.head].at
                })
            && self.next >= self.now
            && match self.calc {
                Calculation::Idle => self.stage == NEVER,
                Calculation::Command { start, .. } => start <= self.now && self.stage < NEVER,
                Calculation::Square { lane, input, .. } => {
                    lane < 3 && i16::try_from(input).is_ok() && self.stage < NEVER
                }
            }
    }
}

emu_common::state_enum!(Calculation, 0 => Idle, 1 => Command {word,start,pending_outputs}, 2 => Square {word,lane,input});
