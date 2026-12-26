#![no_std]

mod cop0;
mod cop2;
mod counted_loop;
mod execute;
mod memory;

pub use cop2::{Cop2, TimedCop2};

/// Counts for one event-bounded burst. A successful proof counts only
/// guest ticks that were skipped, excluding the interpreted trial lap.
#[derive(Default, Debug)]
pub struct BurstStats {
    pub ram_wait_ticks: u32,
    pub gte_wait_ticks: u32,
    pub interlocks: u32,
    pub period_attempts: u32,
    pub period_hits: u32,
    pub period_ticks: u32,
    pub counted_attempts: u32,
    pub counted_hits: u32,
    pub counted_ticks: u32,
}

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Width {
    Byte,
    Half,
    Word,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BusFault {
    Unmapped,
    Unsupported,
}

/// Offset in a mirrored R3000A RAM window with direct user, cached kernel and
/// uncached kernel aliases. The board supplies its current physical window.
#[inline]
pub fn direct_ram_offset<const CAPACITY: u32>(address: u32, window: u32) -> Option<usize> {
    const { assert!(CAPACITY.is_power_of_two()) };
    let physical = address & 0x1fff_ffff;
    (matches!(address >> 29, 0 | 4 | 5) && physical < window)
        .then_some((physical & (CAPACITY - 1)) as usize)
}

/// Ordinary instruction reads and data addresses whose accesses have no device
/// side effects. Failed RAM writes must leave memory unchanged.
pub trait PlainMemory: Bus {
    fn instruction(&self, pc: u32) -> Option<u32>;

    /// Build an instruction reader for an uninterrupted, ordinary-memory burst.
    /// Address translation is stable until the next device access. Fetch from
    /// live memory on each call so in-burst stores can replace instructions.
    fn burst_reader(&self, _pc: u32) -> impl Fn(&Self, u32) -> Option<u32> + use<Self>
    where
        Self: Sized,
    {
        Self::instruction
    }
    fn is_ram(&self, address: u32) -> bool;

    /// Physical word identity in direct executable RAM, shared by all mirrors.
    /// Lending this word and fetching its instruction must see the same bytes.
    fn ram_word_id(&self, _address: u32) -> Option<usize> {
        None
    }

    /// A side-effect-free load whose value cannot change before the board's
    /// deadline for this uninterrupted CPU slice. Unknown registers use step.
    fn stable_load(&self, _address: u32, _width: Width) -> Option<u32> {
        None
    }

    /// A side-effect-free value at one issue tick in the current burst.
    /// A changing value cannot justify skipping any future loop iteration.
    fn timed_load(&self, address: u32, width: Width, _elapsed: u32) -> Option<u32> {
        self.stable_load(address, width)
    }

    /// The CPU supplies a word-aligned address. A board can lend four RAM bytes
    /// when reading or writing them has exactly the effects of a bus transfer.
    /// Return None for devices or memory that needs a board callback.
    fn ram_word_mut(&mut self, _address: u32) -> Option<&mut [u8; 4]> {
        None
    }

    /// Same word and load timing as independent lookups, with one address
    /// translation on boards that can distinguish RAM and scratch in one pass.
    fn timed_word(&mut self, address: u32) -> Option<(&mut [u8; 4], u32)> {
        let wait = self.load_wait(address);
        self.ram_word_mut(address).map(|bytes| (bytes, wait))
    }
}

pub trait Bus {
    /// Extra ticks after issuing a successful CPU data load. Instruction
    /// fetches, DMA, and stores do not use the CPU read timing.
    fn load_wait(&self, _addr: u32) -> u32 {
        0
    }

    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault>;
    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault>;
    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault>;
    /// SB retains the source register on the bus. Ordinary byte devices
    /// sample the low lane, but the PS1 SPU samples the low halfword.
    fn write_byte(&mut self, addr: u32, source: u32) -> Result<(), BusFault> {
        self.write(addr, Width::Byte, source & 0xff)
    }
    fn write_masked32(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault>;

    /// A store while COP0 SR bit 16 isolates the cache. It reaches the cache,
    /// never memory; a bus that models no cache can refuse it.
    fn isolated_store(&mut self, _addr: u32) -> Result<(), BusFault> {
        Err(BusFault::Unsupported)
    }

    /// A load into r0: the program cannot observe the value. The access still
    /// happens, with any read side effects, but a device whose current value
    /// is unknown can answer without inventing one.
    fn read_discarded(&mut self, addr: u32, width: Width) -> Result<(), BusFault> {
        self.read(addr, width).map(drop)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Retired,
    Exception(u8),
    Unsupported,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Load {
    reg: u8,
    value: u32,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct DelaySlot {
    branch_pc: u32,
    taken: bool,
}

enum Effect {
    Next,
    Write(u8, u32),
    Load(u8, u32),
    Branch { target: Option<u32>, link: u8 },
}

enum Fault {
    Interrupt,
    LoadAddress(u32),
    StoreAddress(u32),
    InstructionBus,
    DataBus,
    Syscall,
    Break,
    Reserved,
    Coprocessor(u8),
    Overflow,
    Unsupported,
}

impl BusFault {
    fn at(self, unmapped: Fault) -> Fault {
        match self {
            Self::Unmapped => unmapped,
            Self::Unsupported => Fault::Unsupported,
        }
    }
}

impl From<BusFault> for Fault {
    fn from(fault: BusFault) -> Self {
        fault.at(Self::DataBus)
    }
}

#[repr(C, align(64))]
pub struct Cpu {
    regs: [u32; 32],
    pc: u32,
    next_pc: u32,
    hi: u32,
    lo: u32,
    pending: Load,
    delay_slot: Option<DelaySlot>,
    cop0: [u32; 16],
    // Derived from instruction bytes only. Excluded from serialized state.
    decoded: [execute::Special; 256],
}

/// Everything that an instruction can change inside the processor.
#[derive(Clone, Copy)]
pub struct Registers {
    regs: [u32; 32],
    pc: u32,
    next_pc: u32,
    hi: u32,
    lo: u32,
    pending: Load,
    delay_slot: Option<DelaySlot>,
    cop0: [u32; 16],
}

impl Cpu {
    pub fn registers(&self) -> Registers {
        Registers {
            regs: self.regs,
            pc: self.pc,
            next_pc: self.next_pc,
            hi: self.hi,
            lo: self.lo,
            pending: self.pending,
            delay_slot: self.delay_slot,
            cop0: self.cop0,
        }
    }

    pub fn restore(&mut self, saved: &Registers) {
        self.regs = saved.regs;
        self.pc = saved.pc;
        self.next_pc = saved.next_pc;
        self.hi = saved.hi;
        self.lo = saved.lo;
        self.pending = saved.pending;
        self.delay_slot = saved.delay_slot;
        self.cop0 = saved.cop0;
    }

    /// The next step makes no data access, whether or not it traps.
    pub fn next_is_internal(&self, bus: &impl PlainMemory) -> bool {
        self.interrupt_pending()
            || self.pc & 3 == 0
                && bus
                    .instruction(self.pc)
                    .is_some_and(|word| word >> 26 < 0x12)
    }

    pub fn new(pc: u32) -> Self {
        let mut cop0 = [0; 16];
        cop0[cop0::PRID] = 2;
        Self {
            regs: [0; 32],
            pc,
            next_pc: pc.wrapping_add(4),
            hi: 0,
            lo: 0,
            pending: Load::default(),
            delay_slot: None,
            cop0,
            decoded: [execute::Special::default(); 256],
        }
    }

    /// The state after a hardware reset: the ROM reset vector with SR.BEV set,
    /// so exceptions also vector into ROM until the firmware clears it.
    pub fn power_on() -> Self {
        let mut cpu = Self::new(0xbfc0_0000);
        cpu.cop0[cop0::STATUS] = cop0::BEV;
        cpu
    }

    /// PS2 I/O processor reset state, with its own processor revision.
    pub fn power_on_iop() -> Self {
        let mut cpu = Self::power_on();
        cpu.cop0[cop0::PRID] = 0x1f;
        cpu
    }

    #[inline]
    pub fn reg(&self, index: u8) -> u32 {
        self.regs.get(usize::from(index)).copied().unwrap_or(0)
    }

    #[inline]
    pub fn set_reg(&mut self, index: u8, value: u32) {
        if (1..32).contains(&index) {
            self.regs[usize::from(index)] = value;
            if self.pending.reg == index {
                self.pending = Load::default();
            }
        }
    }

    pub fn pc(&self) -> u32 {
        self.pc
    }

    pub fn hi(&self) -> u32 {
        self.hi
    }

    pub fn lo(&self) -> u32 {
        self.lo
    }

    pub fn cp0(&self, index: u8) -> u32 {
        self.cop0.get(usize::from(index)).copied().unwrap_or(0)
    }

    /// Step without a COP2 unit. CU2 clear traps; CU2 set still refuses COP2.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> Step {
        self.step_inner(bus, None, None, &mut 0)
    }

    /// Step with a machine-owned COP2. The CPU retains no reference to the unit.
    /// CU2 changes apply at instruction boundaries. An interrupt taken at a
    /// GTE command first executes the command, as below.
    pub fn step_with_cop2<B: Bus>(&mut self, bus: &mut B, cop2: &mut impl Cop2) -> Step {
        self.step_inner(bus, Some(cop2), None, &mut 0)
    }

    /// Complete the scalar step immediately following run_plain_until_scalar.
    /// Discard the word on any intervening DMA, callback, PC or RAM change.
    /// In particular, interrupt handling still performs its own GTE fetch.
    pub fn step_after_plain<B: Bus>(
        &mut self,
        bus: &mut B,
        cop2: &mut impl Cop2,
        word: Option<u32>,
    ) -> Step {
        self.step_inner(bus, Some(cop2), word, &mut 0)
    }

    /// As step_after_plain, also reporting the data bus wait separately
    /// from the issue tick. An exception or refused operation has no wait.
    pub fn step_after_plain_timed<B: Bus>(
        &mut self,
        bus: &mut B,
        cop2: &mut impl Cop2,
        word: Option<u32>,
    ) -> (Step, u32) {
        let mut wait = 0;
        let step = self.step_inner(bus, Some(cop2), word, &mut wait);
        (step, wait)
    }

    /// Are the next instructions confined to a side-effect-free J/NOP
    /// loop? The board must keep memory and interrupts stable until issue.
    pub fn idle_jump(&self, bus: &impl PlainMemory) -> bool {
        let pc = self.pc;
        let next = self.next_pc;
        if (pc | next) & (self.burst_access().privilege | 3) != 0
            || self.interrupt_pending()
            || pc.abs_diff(next) != 4
            || (pc ^ next) & 0xf000_0000 != 0
        {
            return false;
        }
        let top = pc.min(next);
        bus.instruction(top) == Some(0x0800_0000 | (top >> 2 & 0x03ff_ffff))
            && bus.instruction(top + 4) == Some(0)
    }

    /// Probe from a taken back edge. Require a fixed point including the
    /// delayed load and branch latches. The IOP maps aligned local data
    /// and instruction reads identically. Never call a device read here.
    pub fn iop_wait_period(&self, bus: &impl PlainMemory) -> Option<u32> {
        if self.next_pc >= self.pc || !self.delay_slot?.taken || self.interrupt_pending() {
            return None;
        }
        let mut pipe = self.pipeline();
        let mut regs = self.regs;
        let forbidden = self.burst_access().privilege | 3;
        for n in 1..=32 {
            if pipe.pc & forbidden != 0 {
                return None;
            }
            let word = bus.instruction(pipe.pc)?;
            let effect = match word >> 26 {
                0 if word == 0 => Effect::Next,
                op @ 1..=15 => Self::primary_integer(&regs, word, op, pipe.next_pc).ok()?,
                35 if !self.unsupported_data_mode() && !self.isolated() => {
                    let addr =
                        regs[(word >> 21 & 31) as usize].wrapping_add_signed(word as i16 as i32);
                    if addr & forbidden != 0 || !bus.is_ram(addr) || bus.load_wait(addr) != 0 {
                        return None;
                    }
                    let rt = (word >> 16 & 31) as u8;
                    let value = bus.instruction(addr)?;
                    Effect::Load(rt, if rt == 0 { 0 } else { value })
                }
                _ => return None,
            };
            pipe.retire(&mut regs, effect);
            if pipe.pc == self.pc && pipe.next_pc == self.next_pc {
                return (pipe.pending == self.pending
                    && pipe.delay_slot == self.delay_slot
                    && regs == self.regs)
                    .then_some(n);
            }
        }
        None
    }

    /// The PS2 scheduler encounters both halves of the BIOS idle loop
    /// in consecutive tiny slices. Recheck both instructions in live IOP
    /// RAM before advancing. Other callers require single-fetch semantics.
    #[inline]
    pub fn run_iop(&mut self, bus: &mut impl PlainMemory, budget: u32) -> u32 {
        if budget != 0 && self.idle_jump(bus) {
            // J self / NOP alternates the same two PCs. Commit any
            // preceding delayed load and reconstruct the exact slot
            // metadata needed by an interrupt on the next grant.
            let top = self.pc.min(self.next_pc);
            let slot = (self.pc == top) == (budget & 1 == 1);
            if self.pending.reg != 0 {
                self.regs[usize::from(self.pending.reg)] = self.pending.value;
            }
            self.pending = Load::default();
            self.pc = top + 4 * u32::from(slot);
            self.next_pc = top + 4 * u32::from(!slot);
            self.delay_slot = slot.then_some(DelaySlot {
                branch_pc: top,
                taken: true,
            });
            return budget;
        }
        if budget >= 3
            && let Some(period) = self.iop_wait_period(bus)
        {
            let tail = budget % period;
            return budget - tail + self.run_plain(bus, tail);
        }
        self.run_plain(bus, budget)
    }

    /// Return elapsed ticks (including waits) before the board's next event.
    /// Fetch each word from live memory, including after a guest store. Leave
    /// traps, MMIO and coprocessor instructions at their original PC so that
    /// the normal instruction path services them at the exact boundary.
    #[inline]
    pub fn run_plain(&mut self, bus: &mut impl PlainMemory, budget: u32) -> u32 {
        if budget != 1 {
            return self.run_plain_until_scalar(bus, budget).0;
        }
        // The IOP commonly gets one tick between DMA grants. A second
        // fetch or a loop probe cannot fit. Use the same checked decoders
        // and retire only an instruction whose data access has no wait.
        let access = self.burst_access();
        if self.interrupt_pending() || self.pc & (access.privilege | 3) != 0 {
            return 0;
        }
        let Some(word) = bus.instruction(self.pc) else {
            return 0;
        };
        let mut wait = 0;
        let effect = match word >> 26 {
            _ if word == 0 => Ok(Effect::Next),
            0..=15 => self.burst_integer(word, self.next_pc),
            op => self.plain_memory(bus, word, op, &mut wait, access, Some(0)),
        };
        if let Ok(effect) = effect
            && wait == 0
        {
            self.retire(effect);
            return 1;
        }
        0
    }

    /// Return a side-effect-free fetch only when ordinary execution stopped
    /// at that instruction. The board may reuse it within this device budget.
    pub fn run_plain_until_scalar(
        &mut self,
        bus: &mut impl PlainMemory,
        budget: u32,
    ) -> (u32, Option<u32>) {
        self.run_burst::<false, _>(
            bus,
            budget,
            true,
            &mut BurstStats::default(),
            |_, _, _, _, _| (Err(Fault::Unsupported), 0),
        )
    }

    #[inline(always)]
    fn load_wait(&self, bus: &impl Bus, word: u32) -> u32 {
        let base = self.regs[((word >> 21) & 31) as usize];
        bus.load_wait(base.wrapping_add_signed(i32::from(word as i16)))
    }

    fn run_burst<const COUNT: bool, B: PlainMemory>(
        &mut self,
        bus: &mut B,
        budget: u32,
        probe_period: bool,
        stats: &mut BurstStats,
        mut cop2: impl FnMut(&Self, &mut B, u32, u32, u32) -> (Result<Effect, Fault>, u32),
    ) -> (u32, Option<u32>) {
        if self.interrupt_pending() {
            return (0, None);
        }
        // Avoid copying every register on the short turns between MMIO reads.
        // A taken back edge gives a second chance to prove a period below.
        let tried_period = probe_period && budget >= 192;
        let mut elapsed = if tried_period {
            self.read_only_period::<COUNT>(bus, budget, stats)
        } else {
            0
        };
        // Probe at most one backward branch per device budget. A failed
        // proof leaves memory and pipeline state exactly as they were.
        let mut may_probe = true;
        let fetch = bus.burst_reader(self.pc);
        // A burst exits before COP0 changes privilege or handles an exception.
        // Check alignment and the user address range with the same mask.
        let access = self.burst_access();
        let forbidden = access.privilege | 3;
        // Keep the pipeline local between observations. The loop proofs
        // and COP2 decoder see the full pipeline. Only merging loads use
        // the pending latch in the ordinary memory path.
        let mut pipe = self.pipeline();
        let stopped = 'run: {
            'burst: while elapsed < budget && pipe.pc & forbidden == 0 {
                let Some(mut word) = fetch(bus, pipe.pc) else {
                    break;
                };
                // SLL r0,r0,0 still consumes a tick and retires a load or branch delay.
                if word == 0 {
                    let back_edge = may_probe
                        && budget - elapsed > 64
                        && pipe.delay_slot.is_some()
                        && pipe.next_pc < pipe.pc;
                    pipe.retire(&mut self.regs, Effect::Next);
                    elapsed += 1;
                    if !back_edge || pipe.pc & forbidden != 0 {
                        continue;
                    }
                    may_probe = false;
                    // Reuse the *live* first fetch whether the loop proof succeeds
                    // or fails. No stores, callbacks or remaps intervene here.
                    let Some(first) = fetch(bus, pipe.pc) else {
                        break;
                    };
                    self.set_pipeline(pipe);
                    let left = budget - elapsed;
                    if first >> 26 == 0x23 {
                        if COUNT {
                            stats.counted_attempts += 1;
                        }
                        if let Some(ticks) =
                            self.counted_loop::<COUNT>(bus, left, first, &mut stats.ram_wait_ticks)
                        {
                            if COUNT {
                                stats.counted_hits += 1;
                                stats.counted_ticks += ticks;
                            }
                            elapsed += ticks;
                            continue;
                        }
                    }
                    if !tried_period {
                        elapsed += self.read_only_period::<COUNT>(bus, left, stats);
                        pipe = self.pipeline();
                        continue;
                    }
                    if first == 0 {
                        continue;
                    }
                    word = first;
                }
                // Consume one live delay-slot fetch for either a forward
                // branch or a load. Keep backward edges on the loop-proof path.
                // A filled slot uses the same decoder, including its normal
                // scalar exit when the instruction touches a device.
                loop {
                    let op = word >> 26;
                    let idle_jump;
                    if op < 0x10 {
                        let pc = pipe.pc;
                        let Ok(effect) = self.burst_integer(word, pipe.next_pc) else {
                            break 'run Some(word);
                        };
                        let branch = matches!(effect, Effect::Branch { .. });
                        pipe.retire(&mut self.regs, effect);
                        elapsed += 1;
                        idle_jump = op == 2 && pipe.next_pc == pc && pipe.pc == pc.wrapping_add(4);
                        if !branch || pipe.next_pc < pipe.pc && !idle_jump {
                            continue 'burst;
                        }
                    } else if matches!(op, 0x12 | 0x32 | 0x3a) {
                        let wait = if op == 0x32 {
                            self.load_wait(bus, word)
                        } else {
                            0
                        };
                        // LWC2 queues a transfer at issue. Check the deadline
                        // before the port can accept it.
                        if wait >= budget - elapsed {
                            break 'run Some(word);
                        }
                        self.set_pipeline(pipe);
                        let (effect, held) = cop2(self, bus, word, elapsed, wait);
                        elapsed += held;
                        if COUNT && held != 0 {
                            stats.gte_wait_ticks += held;
                            stats.interlocks += 1;
                        }
                        let Ok(effect) = effect else {
                            break 'run Some(word);
                        };
                        pipe.retire(&mut self.regs, effect);
                        elapsed += wait;
                        if COUNT {
                            stats.ram_wait_ticks += wait;
                        }
                        elapsed += 1;
                        continue 'burst;
                    } else {
                        let mut wait = 0;
                        if matches!(op, 0x22 | 0x26) {
                            self.pending = pipe.pending;
                        }
                        let Ok(effect) =
                            self.plain_memory(bus, word, op, &mut wait, access, Some(elapsed))
                        else {
                            break 'run Some(word);
                        };
                        // Stores have no read wait and must never be replayed.
                        let Effect::Load(reg, value) = effect else {
                            pipe.retire(&mut self.regs, effect);
                            elapsed += 1;
                            continue 'burst;
                        };
                        if wait >= budget - elapsed {
                            break 'run Some(word);
                        }
                        if COUNT {
                            stats.ram_wait_ticks += wait;
                        }
                        elapsed += wait + 1;
                        // Only read the slot if it will issue in this budget. A
                        // load in a branch delay slot can land at a nonadjacent PC.
                        let slot = if elapsed < budget && pipe.next_pc & forbidden == 0 {
                            fetch(bus, pipe.next_pc)
                        } else {
                            None
                        };
                        if slot == Some(0) {
                            // No observer between the load and NOP. Retiring a
                            // write handles cancellation of a prior load to the
                            // same register, without spilling a new pending load.
                            pipe.retire(&mut self.regs, Effect::Write(reg, value));
                            pipe.pc = pipe.next_pc;
                            pipe.next_pc = pipe.pc.wrapping_add(4);
                            elapsed += 1;
                            continue 'burst;
                        }
                        pipe.retire(&mut self.regs, Effect::Load(reg, value));
                        let Some(next) = slot else { break 'burst };
                        word = next;
                        continue;
                    }
                    if elapsed == budget || pipe.pc & forbidden != 0 {
                        break 'burst;
                    }
                    let Some(slot) = fetch(bus, pipe.pc) else {
                        break 'burst;
                    };
                    if slot == 0 {
                        // A J to itself with a NOP slot repeats every two ticks.
                        // The first J has committed any pending load. An even
                        // remainder stops here in the same delay slot.
                        if idle_jump {
                            if (budget - elapsed) & 1 != 0 {
                                pipe.retire(&mut self.regs, Effect::Next);
                            }
                            elapsed = budget;
                            break 'burst;
                        }
                        // A NOP commits a delayed load at the end of its own tick.
                        pipe.retire(&mut self.regs, Effect::Next);
                        elapsed += 1;
                        continue 'burst;
                    }
                    word = slot;
                }
            }
            None
        };
        self.set_pipeline(pipe);
        (elapsed, stopped)
    }

    /// Repeat a complete period only if ordinary, read-only instructions
    /// reproduce every CPU register and pipeline latch before the next event.
    /// Stores, changing MMIO, exceptions and coprocessor operations end the attempt.
    #[inline(never)]
    fn read_only_period<const COUNT: bool>(
        &mut self,
        bus: &mut impl PlainMemory,
        budget: u32,
        stats: &mut BurstStats,
    ) -> u32 {
        if COUNT {
            stats.period_attempts += 1;
        }
        let waits = &mut stats.ram_wait_ticks;
        let access = self.burst_access();
        let (pc, next_pc) = (self.pc, self.next_pc);
        let registers = self.regs;
        let pending = self.pending;
        let delay = self.delay_slot;
        let hi_lo = (self.hi, self.lo);
        let mut elapsed = 0;
        let mut period_wait = 0;
        for _ in 0..16 {
            if elapsed == budget || self.pc & (access.privilege | 3) != 0 {
                return elapsed;
            }
            let Some(word) = bus.instruction(self.pc) else {
                return elapsed;
            };
            let effect = match word >> 26 {
                0..=0x0f => self.execute(bus, word, None),
                op @ 0x20..=0x26 => {
                    let mut wait = 0;
                    let Ok(effect) = self.plain_memory(bus, word, op, &mut wait, access, None)
                    else {
                        return elapsed;
                    };
                    if wait >= budget - elapsed {
                        return elapsed;
                    }
                    if COUNT {
                        period_wait += wait;
                        *waits += wait;
                    }
                    elapsed += wait;
                    Ok(effect)
                }
                _ => return elapsed,
            };
            let Ok(effect) = effect else {
                return elapsed;
            };
            self.retire(effect);
            elapsed += 1;
            if (self.pc, self.next_pc) == (pc, next_pc) {
                if self.pending == pending
                    && self.delay_slot == delay
                    && (self.hi, self.lo) == hi_lo
                    && self.regs == registers
                {
                    let laps = budget / elapsed;
                    if COUNT {
                        *waits += (laps - 1) * period_wait;
                        stats.period_hits += u32::from(laps > 1);
                        stats.period_ticks += (laps - 1) * elapsed;
                    }
                    return laps * elapsed;
                }
                return elapsed;
            }
        }
        elapsed
    }

    fn step_inner<B: Bus>(
        &mut self,
        bus: &mut B,
        cop2: Option<&mut dyn Cop2>,
        fetched: Option<u32>,
        wait: &mut u32,
    ) -> Step {
        if self.interrupt_pending() {
            return self.interrupt(bus, cop2);
        }
        let result = self.check_address(self.pc, 3, false).and_then(|()| {
            let word = match fetched {
                Some(word) => word,
                None => bus
                    .fetch32(self.pc)
                    .map_err(|fault| fault.at(Fault::InstructionBus))?,
            };
            let effect = self.execute(bus, word, cop2)?;
            if matches!(word >> 26, 0x20..=0x26 | 0x32) {
                *wait = self.load_wait(bus, word);
            }
            Ok(effect)
        });
        match result {
            Ok(effect) => {
                self.retire(effect);
                Step::Retired
            }
            Err(fault) => self.raise(fault),
        }
    }

    /// On hardware a GTE command at the interrupted PC has already issued
    /// when the interrupt is taken, and EPC still points at it; the BIOS
    /// handler skips such a command on return (psx-spx, GTE and BIOS
    /// interrupt notes). So execute it, then take the interrupt with EPC at
    /// the command. A busy GTE declines it without effects, and the machine
    /// retries the whole step.
    fn interrupt<B: Bus>(&mut self, bus: &mut B, cop2: Option<&mut dyn Cop2>) -> Step {
        if cop2.is_some()
            && self.coprocessor_enabled(2)
            && self.check_address(self.pc, 3, false).is_ok()
            && let Ok(word) = bus.fetch32(self.pc)
            && word >> 25 == 0x25
        {
            match self.execute(bus, word, cop2) {
                Ok(_) => {}
                Err(Fault::Unsupported) => return Step::Unsupported,
                Err(fault) => return self.raise(fault),
            }
        }
        self.raise(Fault::Interrupt)
    }

    fn check_address(&self, addr: u32, align_mask: u32, store: bool) -> Result<(), Fault> {
        if addr & align_mask == 0 && (addr < 0x8000_0000 || !self.user_mode()) {
            Ok(())
        } else if store {
            Err(Fault::StoreAddress(addr))
        } else {
            Err(Fault::LoadAddress(addr))
        }
    }

    fn pipeline(&self) -> Pipeline {
        Pipeline {
            pc: self.pc,
            next_pc: self.next_pc,
            pending: self.pending,
            delay_slot: self.delay_slot,
        }
    }

    fn set_pipeline(&mut self, p: Pipeline) {
        self.pc = p.pc;
        self.next_pc = p.next_pc;
        self.pending = p.pending;
        self.delay_slot = p.delay_slot;
    }

    #[inline(always)]
    fn retire(&mut self, effect: Effect) {
        let mut pipe = self.pipeline();
        pipe.retire(&mut self.regs, effect);
        self.set_pipeline(pipe);
    }
}

#[derive(Clone, Copy)]
struct Pipeline {
    pc: u32,
    next_pc: u32,
    pending: Load,
    delay_slot: Option<DelaySlot>,
}

impl Pipeline {
    #[inline(always)]
    fn retire(&mut self, regs: &mut [u32; 32], effect: Effect) {
        let branch_pc = self.pc;
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        self.delay_slot = None;
        let previous = self.pending;
        let mut pending = Load::default();
        let destination = match effect {
            Effect::Next => 0,
            Effect::Write(reg, value) => {
                if reg != 0 {
                    regs[usize::from(reg & 31)] = value;
                }
                reg
            }
            Effect::Load(reg, value) => {
                pending = Load { reg, value };
                reg
            }
            Effect::Branch { target, link } => {
                if link != 0 {
                    regs[usize::from(link & 31)] = self.next_pc;
                }
                self.delay_slot = Some(DelaySlot {
                    branch_pc,
                    taken: target.is_some(),
                });
                if let Some(target) = target {
                    self.next_pc = target;
                }
                link
            }
        };
        self.pending = pending;
        if previous.reg != 0 && previous.reg != destination {
            regs[usize::from(previous.reg & 31)] = previous.value;
        }
    }
}

emu_common::state_fields!(Load, reg, value ; |s| s.reg < 32);

emu_common::state_fields!(DelaySlot, branch_pc, taken);

emu_common::state_fields!(
    Cpu,
    regs, pc, next_pc, hi, lo, pending, delay_slot, cop0;
    |s| s.regs[0] == 0
);
