#![no_std]

mod cop0;
mod cop2;
mod execute;
mod memory;

pub use cop2::Cop2;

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

pub trait Bus {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault>;
    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault>;
    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault>;
    fn write_masked32(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Retired,
    Exception(u8),
    Unsupported,
}

#[derive(Clone, Copy, Default)]
struct Load {
    reg: u8,
    value: u32,
}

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

    pub fn reg(&self, index: u8) -> u32 {
        self.regs.get(usize::from(index)).copied().unwrap_or(0)
    }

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
        self.step_inner(bus, None)
    }

    /// Step with a machine-owned COP2. The CPU retains no reference to the unit.
    /// CU2 changes apply at instruction boundaries. IRQ sampling still precedes
    /// fetch, so this does not model a GTE command issuing concurrently with IRQ entry.
    pub fn step_with_cop2<B: Bus>(&mut self, bus: &mut B, cop2: &mut impl Cop2) -> Step {
        self.step_inner(bus, Some(cop2))
    }

    fn step_inner<B: Bus>(&mut self, bus: &mut B, cop2: Option<&mut dyn Cop2>) -> Step {
        if self.interrupt_pending() {
            return self.raise(Fault::Interrupt);
        }
        let result = self.check_address(self.pc, 3, false).and_then(|()| {
            let word = bus
                .fetch32(self.pc)
                .map_err(|fault| fault.at(Fault::InstructionBus))?;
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

    fn check_address(&self, addr: u32, align_mask: u32, store: bool) -> Result<(), Fault> {
        if addr & align_mask == 0 && (addr < 0x8000_0000 || !self.user_mode()) {
            Ok(())
        } else if store {
            Err(Fault::StoreAddress(addr))
        } else {
            Err(Fault::LoadAddress(addr))
        }
    }

    fn retire(&mut self, effect: Effect) {
        let branch_pc = self.pc;
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        self.delay_slot = None;
        let previous = core::mem::take(&mut self.pending);
        let destination = match effect {
            Effect::Next => 0,
            Effect::Write(reg, value) => {
                self.set_reg(reg, value);
                reg
            }
            Effect::Load(reg, value) => {
                self.pending = Load { reg, value };
                reg
            }
            Effect::Branch { target, link } => {
                self.set_reg(link, self.next_pc);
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
        if previous.reg != destination {
            self.set_reg(previous.reg, previous.value);
        }
    }
}
