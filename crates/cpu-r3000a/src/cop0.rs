use crate::{Cpu, Effect, Fault, Step};

const TAR: usize = 6;
const DCIC: usize = 7;
const BAD_VADDR: usize = 8;
pub(super) const STATUS: usize = 12;
const CAUSE: usize = 13;
const EPC: usize = 14;
pub(super) const PRID: usize = 15;

const IE: u32 = 1;
const USER: u32 = 1 << 1;
const ISOLATE: u32 = 1 << 16;
pub(super) const BEV: u32 = 1 << 22;
const REVERSE_ENDIAN: u32 = 1 << 25;
const IP: u32 = 0xff00;
const SOFTWARE_IP: u32 = 0x0300;
const IP2: u32 = 1 << 10;
const BRANCH_TAKEN: u32 = 1 << 30;
const BRANCH_DELAY: u32 = 1 << 31;

impl Cpu {
    pub(super) fn user_mode(&self) -> bool {
        self.cop0[STATUS] & USER != 0
    }

    pub(super) fn unsupported_data_mode(&self) -> bool {
        self.user_mode() && self.cop0[STATUS] & REVERSE_ENDIAN != 0
    }

    pub(super) fn isolated(&self) -> bool {
        self.cop0[STATUS] & ISOLATE != 0
    }

    pub(super) fn coprocessor_enabled(&self, num: u8) -> bool {
        (num == 0 && !self.user_mode()) || self.cop0[STATUS] & (1 << (28 + num)) != 0
    }

    pub fn set_external_irq(&mut self, high: bool) {
        if high {
            self.cop0[CAUSE] |= IP2;
        } else {
            self.cop0[CAUSE] &= !IP2;
        }
    }

    pub(super) fn interrupt_pending(&self) -> bool {
        let status = self.cop0[STATUS];
        status & IE != 0 && status & self.cop0[CAUSE] & IP != 0
    }

    pub(super) fn execute_cop0(
        &mut self,
        word: u32,
        rs: u8,
        rt: u8,
        rd: u8,
        t: u32,
    ) -> Result<Effect, Fault> {
        if !self.coprocessor_enabled(0) {
            return Err(Fault::Coprocessor(0));
        }
        let index = usize::from(rd);
        match rs {
            0 | 4 if matches!(index, 0..=2 | 4 | 10) => Err(Fault::Reserved),
            0 | 4 if index > PRID => Err(Fault::Unsupported),
            0 => Ok(Effect::Load(rt, self.cop0[index])),
            4 => {
                match index {
                    3 | 5 | 9 | 11 => self.cop0[index] = t,
                    DCIC => {
                        if t & 0x0080_3000 != 0 {
                            return Err(Fault::Unsupported);
                        }
                        self.cop0[DCIC] = t & 0xff80_f03f;
                    }
                    STATUS => self.cop0[STATUS] = t & 0xf27f_ff3f,
                    CAUSE => {
                        self.cop0[CAUSE] = (self.cop0[CAUSE] & !SOFTWARE_IP) | (t & SOFTWARE_IP);
                    }
                    _ => {}
                }
                Ok(Effect::Next)
            }
            8 => Err(Fault::Coprocessor(0)),
            16..=31 if word & 0x3f == 0x10 => {
                let status = self.cop0[STATUS];
                self.cop0[STATUS] = (status & !0x0f) | ((status >> 2) & 0x0f);
                Ok(Effect::Next)
            }
            _ => Err(Fault::Reserved),
        }
    }

    pub(super) fn raise(&mut self, fault: Fault) -> Step {
        let mut cause = self.cop0[CAUSE] & IP;
        let code = match fault {
            Fault::Unsupported => return Step::Unsupported,
            Fault::Interrupt => 0,
            Fault::LoadAddress(addr) => {
                self.cop0[BAD_VADDR] = addr;
                4
            }
            Fault::StoreAddress(addr) => {
                self.cop0[BAD_VADDR] = addr;
                5
            }
            Fault::InstructionBus => 6,
            Fault::DataBus => 7,
            Fault::Syscall => 8,
            Fault::Break => 9,
            Fault::Reserved => 10,
            Fault::Coprocessor(num) => {
                cause |= u32::from(num) << 28;
                11
            }
            Fault::Overflow => 12,
        };
        let previous = core::mem::take(&mut self.pending);
        self.set_reg(previous.reg, previous.value);
        self.cop0[EPC] = if let Some(slot) = self.delay_slot.take() {
            cause |= BRANCH_DELAY;
            if slot.taken {
                cause |= BRANCH_TAKEN;
            }
            self.cop0[TAR] = self.next_pc;
            slot.branch_pc
        } else {
            self.pc
        };
        self.cop0[CAUSE] = cause | (u32::from(code) << 2);
        let status = self.cop0[STATUS];
        self.cop0[STATUS] = (status & !0x3f) | ((status << 2) & 0x3f);
        self.pc = if status & BEV == 0 {
            0x8000_0080
        } else {
            0xbfc0_0180
        };
        self.next_pc = self.pc.wrapping_add(4);
        Step::Exception(code)
    }
}
