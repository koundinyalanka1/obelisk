#[derive(Default)]
pub(super) struct Fifo {
    words: [u128; 32],
    head: usize,
    len: usize,
}
emu_common::state_fields!(Fifo,words,head,len;|f|f.head<32&&f.len<=32);
impl Fifo {
    pub fn empty(&self) -> bool {
        self.len == 0
    }
    pub fn push(&mut self, v: u128) -> bool {
        if self.len == 32 {
            return false;
        }
        self.words[(self.head + self.len) % 32] = v;
        self.len += 1;
        true
    }
    pub fn pop(&mut self) -> Option<u128> {
        if self.len == 0 {
            return None;
        }
        let v = self.words[self.head];
        self.head = (self.head + 1) % 32;
        self.len -= 1;
        Some(v)
    }
}
#[derive(Default)]
pub(super) struct Sif {
    pub to_ee: Fifo,
    pub to_iop: Fifo,
    regs: [u32; 8],
    pub reset: bool,
}
emu_common::state_fields!(Sif, to_ee, to_iop, regs, reset);
impl Sif {
    pub fn read(&self, reg: usize, iop: bool) -> u32 {
        self.regs[reg]
            | if reg != 4 {
                0
            } else if iop {
                0xf0000002
            } else {
                0xf0000102
            }
    }
    pub fn write(&mut self, r: usize, v: u32, iop: bool) {
        if super::debug_env("OBELISK_PS2_TRACE") {
            eprintln!("SIF write r={} iop={} v={:#010x}", r, iop, v);
        }
        match (r, iop) {
            (0, false) | (1, true) | (6, _) => self.regs[r] = v,
            (2, false) | (3, true) => self.regs[r] |= v,
            (2, true) | (3, false) => self.regs[r] &= !v,
            (4, true) => self.regs[4] ^= v & 0xf0,
            (4, false) => {
                self.regs[4] = (self.regs[4] & !0x100) | (v & 0x100);
                if v & 0x10000 != 0 {
                    *self = Self {
                        reset: true,
                        ..Self::default()
                    }
                }
            }
            _ => (),
        }
    }
}
// ps2-debug accessors for the bring-up register dump.
#[cfg(feature = "ps2-debug")]
impl Sif {
    pub fn debug_regs(&self) -> [u32; 8] {
        self.regs
    }
}
#[cfg(feature = "ps2-debug")]
impl Fifo {
    pub fn debug_len(&self) -> usize {
        self.len
    }
}
