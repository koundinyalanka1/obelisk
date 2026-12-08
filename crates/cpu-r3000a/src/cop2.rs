use crate::{Bus, Cpu, Effect, Fault, Width};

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
    fn read_control(&self, index: u8) -> u32;
    fn write_control(&mut self, index: u8, value: u32);

    /// Execute the low 25 instruction bits. Return `false` without changing
    /// guest state for a declined command; the CPU will not retire it.
    fn command(&mut self, imm25: u32) -> bool;
}

impl Cpu {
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
                cop2.write_data(rt, value);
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
