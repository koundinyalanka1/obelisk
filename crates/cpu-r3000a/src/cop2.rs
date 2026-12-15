use crate::{Bus, Cpu, Effect, Fault, PlainMemory, Width};

/// A machine-owned coprocessor 2, accessed at instruction boundaries.
///
/// Data and control indices are each in `0..32`. Reads must have no guest-visible
/// side effects: an SWC2 may still fault on the bus after sampling its source.
/// The CPU models GPR load delays; the machine schedules coprocessor latency.
pub trait Cop2 {
    /// Called before a CPU register read (including the source of SWC2).
    /// A busy unit can decline the instruction without effects, report its
    /// wait to its owning scheduler, and retain the fetched instruction for
    /// retry at the same PC. As with a declined command, the CPU returns
    /// `Step::Unsupported` without retiring.
    fn ready_for_read(&mut self, _instruction: u32) -> bool {
        true
    }

    fn read_data(&self, index: u8) -> u32;
    fn write_data(&mut self, index: u8, value: u32);
    /// LWC2 starts the register transfer when its bus data arrives.
    fn load_data(&mut self, index: u8, value: u32, _wait: u32) {
        self.write_data(index, value);
    }
    fn read_control(&self, index: u8) -> u32;
    fn write_control(&mut self, index: u8, value: u32);

    /// Execute the low 25 instruction bits. Return `false` without changing
    /// guest state for a declined command; the CPU will not retire it.
    fn command(&mut self, imm25: u32) -> bool;
}

/// A coprocessor with a private clock and no asynchronous bus or IRQ effects.
/// The board must service outstanding retries before starting a burst.
pub trait TimedCop2: Cop2 {
    fn advance(&mut self, ticks: u32);
    /// Test the interlock without claiming a retry for the scalar executor.
    fn busy(&self) -> bool;
}

impl Cpu {
    /// Like run_plain_until_scalar, but advance COP2 by exactly the elapsed
    /// ticks. The caller advances the remaining devices separately. Stop
    /// before interlocks, MMIO, traps and any unhandled instruction.
    pub fn run_with_cop2(
        &mut self,
        bus: &mut impl PlainMemory,
        budget: u32,
        port: &mut impl TimedCop2,
    ) -> (u32, Option<u32>) {
        self.run_with_cop2_probe::<false>(bus, budget, port, true, &mut 0)
    }

    /// The board may omit a speculative read-only period check when a
    /// scalar instruction just interrupted the instruction stream.
    /// With COUNT enabled, add memory stall ticks to waits so the board
    /// can report the instruction count independently of elapsed time.
    pub fn run_with_cop2_probe<const COUNT: bool>(
        &mut self,
        bus: &mut impl PlainMemory,
        budget: u32,
        port: &mut impl TimedCop2,
        probe_period: bool,
        waits: &mut u32,
    ) -> (u32, Option<u32>) {
        let mut elapsed = 0;
        let result = self.run_burst::<COUNT, _>(
            bus,
            budget,
            probe_period,
            waits,
            |cpu, bus, word, issued_at, wait| {
                // Commit delayed transfers and results up to the issue tick.
                port.advance(issued_at - elapsed);
                elapsed = issued_at;
                cpu.burst_cop2(bus, word, port, wait)
            },
        );
        port.advance(result.0 - elapsed);
        result
    }

    fn burst_cop2(
        &self,
        bus: &mut impl PlainMemory,
        word: u32,
        port: &mut impl TimedCop2,
        wait: u32,
    ) -> Result<Effect, Fault> {
        let op = word >> 26;
        let rs = ((word >> 21) & 31) as u8;
        // Transfers into COP2 may issue during a command. A blocked read
        // or command must enter the scalar path before it records a retry.
        if op == 0x12 {
            if !matches!(rs, 4 | 6) && port.busy() {
                return Err(Fault::Unsupported);
            }
            return self.execute_cop2(bus, word, Some(port));
        }
        debug_assert!(matches!(op, 0x32 | 0x3a));
        let store = op == 0x3a;
        if !self.coprocessor_enabled(2) || self.isolated() || (store && port.busy()) {
            return Err(Fault::Unsupported);
        }
        let addr = self.reg(rs).wrapping_add_signed(i32::from(word as i16));
        self.check_data_address(addr, 3, store)?;
        let bytes = bus.ram_word_mut(addr).ok_or(Fault::Unsupported)?;
        let rt = ((word >> 16) & 31) as u8;
        if store {
            *bytes = port.read_data(rt).to_le_bytes();
        } else {
            let value = u32::from_le_bytes(*bytes);
            port.load_data(rt, value, wait);
        }
        Ok(Effect::Next)
    }

    pub(super) fn execute_cop2<B: Bus>(
        &self,
        bus: &mut B,
        word: u32,
        cop2: Option<&mut dyn Cop2>,
    ) -> Result<Effect, Fault> {
        if !self.coprocessor_enabled(2) {
            return Err(Fault::Coprocessor(2));
        }
        let cop2 = cop2.ok_or(Fault::Unsupported)?;
        let op = word >> 26;
        let rs = ((word >> 21) & 31) as u8;
        let rt = ((word >> 16) & 31) as u8;
        let offset = i32::from(word as i16);
        if matches!(op, 0x32 | 0x3a) {
            let addr = self.reg(rs).wrapping_add_signed(offset);
            let store = op == 0x3a;
            self.check_data_address(addr, 3, store)?;
            if store {
                if !cop2.ready_for_read(word) {
                    return Err(Fault::Unsupported);
                }
                if !self.isolated_store(bus, addr)? {
                    bus.write(addr, Width::Word, cop2.read_data(rt))?;
                }
            } else {
                let value = bus.read(addr, Width::Word)?;
                cop2.load_data(rt, value, bus.load_wait(addr));
            }
            return Ok(Effect::Next);
        }

        let rd = ((word >> 11) & 31) as u8;
        match (rs, word & 0x3f) {
            (0, 0) if cop2.ready_for_read(word) => Ok(Effect::Load(rt, cop2.read_data(rd))), // MFC2
            (2, 0) if cop2.ready_for_read(word) => Ok(Effect::Load(rt, cop2.read_control(rd))), // CFC2
            (4, 0) => {
                cop2.write_data(rd, self.reg(rt)); // MTC2
                Ok(Effect::Next)
            }
            (6, 0) => {
                cop2.write_control(rd, self.reg(rt)); // CTC2
                Ok(Effect::Next)
            }
            // The PlayStation COP2 condition input is low, not a control register bit.
            // https://psx-spx.consoledev.net/geometrytransformationenginegte/#gte-overview
            (8, _) if rt <= 1 => Ok(self.relative_branch(rt == 0, offset, 0)),
            (16..=31, _) if cop2.command(word & 0x01ff_ffff) => Ok(Effect::Next),
            _ => Err(Fault::Unsupported),
        }
    }
}
