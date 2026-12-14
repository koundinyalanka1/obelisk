#![no_std]

mod cop0;
mod cop2;
mod counted_loop;
mod execute;
mod memory;

pub use cop2::{Cop2, TimedCop2};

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

    /// The CPU supplies a word-aligned address. A board can lend four RAM bytes
    /// when reading or writing them has exactly the effects of a bus transfer.
    /// Return None for devices or memory that needs a board callback.
    fn ram_word_mut(&mut self, _address: u32) -> Option<&mut [u8; 4]> {
        None
    }
}

pub trait Bus {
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
}

impl Cpu {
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
        }
    }

    /// The state after a hardware reset: the ROM reset vector with SR.BEV set,
    /// so exceptions also vector into ROM until the firmware clears it.
    pub fn power_on() -> Self {
        let mut cpu = Self::new(0xbfc0_0000);
        cpu.cop0[cop0::STATUS] = cop0::BEV;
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
        self.step_inner(bus, None, None)
    }

    /// Step with a machine-owned COP2. The CPU retains no reference to the unit.
    /// CU2 changes apply at instruction boundaries. An interrupt taken at a
    /// GTE command first executes the command, as below.
    pub fn step_with_cop2<B: Bus>(&mut self, bus: &mut B, cop2: &mut impl Cop2) -> Step {
        self.step_inner(bus, Some(cop2), None)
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
        self.step_inner(bus, Some(cop2), word)
    }

    /// Retire ordinary integer instructions before the board's next event.
    /// Fetch each word from live memory, including after a guest store. Leave
    /// traps, MMIO and coprocessor instructions at their original PC so that
    /// the normal instruction path services them at the exact boundary.
    pub fn run_plain(&mut self, bus: &mut impl PlainMemory, budget: u32) -> u32 {
        self.run_plain_until_scalar(bus, budget).0
    }

    /// Return a side-effect-free fetch only when ordinary execution stopped
    /// at that instruction. The board may reuse it within this device budget.
    pub fn run_plain_until_scalar(
        &mut self,
        bus: &mut impl PlainMemory,
        budget: u32,
    ) -> (u32, Option<u32>) {
        self.run_burst(bus, budget, |_, _, _, _| Err(Fault::Unsupported))
    }

    fn run_burst<B: PlainMemory>(
        &mut self,
        bus: &mut B,
        budget: u32,
        mut cop2: impl FnMut(&Self, &mut B, u32, u32) -> Result<Effect, Fault>,
    ) -> (u32, Option<u32>) {
        if self.interrupt_pending() {
            return (0, None);
        }
        let mut retired = if budget >= 48 {
            self.read_only_period(bus, budget)
        } else {
            0
        };
        // Probe at most one backward branch per device budget. A failed
        // proof leaves memory and pipeline state exactly as they were.
        let mut may_probe = true;
        while retired < budget && self.check_address(self.pc, 3, false).is_ok() {
            let Some(word) = bus.instruction(self.pc) else {
                break;
            };
            // SLL r0,r0,0 still consumes a tick and retires a load or branch delay.
            if word == 0 {
                let back_edge = may_probe
                    && budget - retired > 64
                    && self.delay_slot.is_some()
                    && self.next_pc < self.pc;
                self.retire(Effect::Next);
                retired += 1;
                if back_edge {
                    may_probe = false;
                    retired += self.counted_loop(bus, budget - retired).unwrap_or(0);
                }
                continue;
            }
            let op = word >> 26;
            let effect = if op < 0x10 {
                self.execute(bus, word, None)
            } else if matches!(op, 0x12 | 0x32 | 0x3a) {
                cop2(self, bus, word, retired)
            } else {
                self.plain_memory(bus, word, op)
            };
            let Ok(effect) = effect else {
                return (retired, Some(word));
            };
            self.retire(effect);
            retired += 1;
        }
        (retired, None)
    }

    /// Repeat a complete period only if ordinary, read-only instructions
    /// reproduce every CPU register and pipeline latch before the next event.
    /// Stores, MMIO, exceptions and coprocessor operations end the attempt.
    fn read_only_period(&mut self, bus: &mut impl PlainMemory, budget: u32) -> u32 {
        let (pc, next_pc) = (self.pc, self.next_pc);
        let registers = self.regs;
        let pending = self.pending;
        let delay = self.delay_slot;
        let hi_lo = (self.hi, self.lo);
        for retired in 0..16 {
            if self.check_address(self.pc, 3, false).is_err() {
                return retired;
            }
            let Some(word) = bus.instruction(self.pc) else {
                return retired;
            };
            let effect = match word >> 26 {
                0..=0x0f => self.execute(bus, word, None),
                op @ 0x20..=0x26 => self.plain_memory(bus, word, op),
                _ => return retired,
            };
            let Ok(effect) = effect else {
                return retired;
            };
            self.retire(effect);
            if (self.pc, self.next_pc) == (pc, next_pc) {
                let period = retired + 1;
                if self.pending == pending
                    && self.delay_slot == delay
                    && (self.hi, self.lo) == hi_lo
                    && self.regs == registers
                {
                    return budget - budget % period;
                }
                return period;
            }
        }
        16
    }

    fn step_inner<B: Bus>(
        &mut self,
        bus: &mut B,
        cop2: Option<&mut dyn Cop2>,
        fetched: Option<u32>,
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
            self.execute(bus, word, cop2)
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

    #[inline(always)]
    fn retire(&mut self, effect: Effect) {
        let branch_pc = self.pc;
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        self.delay_slot = None;
        let previous = core::mem::take(&mut self.pending);
        let destination = match effect {
            Effect::Next => 0,
            Effect::Write(reg, value) => {
                if reg != 0 {
                    self.regs[usize::from(reg & 31)] = value;
                }
                reg
            }
            Effect::Load(reg, value) => {
                self.pending = Load { reg, value };
                reg
            }
            Effect::Branch { target, link } => {
                if link != 0 {
                    self.regs[usize::from(link & 31)] = self.next_pc;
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
        if previous.reg != 0 && previous.reg != destination {
            self.regs[usize::from(previous.reg & 31)] = previous.value;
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
