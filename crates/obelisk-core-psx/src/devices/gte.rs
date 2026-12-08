//! PS1 COP2 register file. FIFOs live in their architectural slots; mirrors
//! and derived registers do not acquire a second independently writable value.

use cpu_r3000a::Cop2;

mod math;
mod port;
mod project;
#[cfg(test)]
mod tests;

pub(crate) use port::GtePort;

#[derive(Default)]
struct Gte {
    data: [u32; 32],
    ctrl: [u32; 32],
}

const FLAG: usize = 31;
const WRITABLE_FLAGS: u32 = 0x7fff_f000;
const ERROR_FLAGS: u32 = 0x7f87_e000; // bits 30..23 and 18..13, not every saturation

fn flags(value: u32) -> u32 {
    (value & WRITABLE_FLAGS) | (u32::from(value & ERROR_FLAGS != 0) << 31)
}

fn signed_half(value: u32) -> u32 {
    value as i16 as i32 as u32
}

impl Cop2 for Gte {
    fn read_data(&self, index: u8) -> u32 {
        match usize::from(index & 31) {
            15 => self.data[14],
            28 | 29 => self.ir().into_iter().enumerate().fold(0, |rgb, (i, ir)| {
                rgb | (((ir >> 7).clamp(0, 31) as u32) << (5 * i))
            }),
            i => self.data[i],
        }
    }

    fn write_data(&mut self, index: u8, value: u32) {
        let i = usize::from(index & 31);
        match i {
            1 | 3 | 5 | 8..=11 => self.data[i] = signed_half(value),
            7 | 16..=19 => self.data[i] = value & 0xffff,
            15 => {
                self.data.copy_within(13..15, 12);
                self.data[14] = value;
            }
            28 => {
                for lane in 0..3 {
                    self.data[9 + lane] = ((value >> (lane * 5)) & 31) << 7;
                }
            }
            29 | 31 => {}
            30 => {
                self.data[30] = value;
                self.data[31] = if (value as i32) < 0 {
                    value.leading_ones()
                } else {
                    value.leading_zeros()
                };
            }
            _ => self.data[i] = value,
        }
    }

    fn read_control(&self, index: u8) -> u32 {
        self.ctrl[usize::from(index & 31)]
    }

    fn write_control(&mut self, index: u8, value: u32) {
        let i = usize::from(index & 31);
        self.ctrl[i] = match i {
            4 | 12 | 20 | 26 | 27 | 29 | 30 => signed_half(value),
            FLAG => flags(value),
            _ => value,
        };
    }

    fn command(&mut self, imm25: u32) -> bool {
        self.issue(imm25)
    }
}

impl Gte {
    fn issue(&mut self, word: u32) -> bool {
        let previous = core::mem::take(&mut self.ctrl[FLAG]);
        match word & 63 {
            0x01 | 0x30 => self.project(word),
            0x06 => self.nclip(),
            0x2d | 0x2e => self.average_z(word & 63 == 0x2e),
            _ if self.math_command(word) => {}
            _ => {
                self.ctrl[FLAG] = previous;
                return false;
            }
        }
        self.ctrl[FLAG] = flags(self.ctrl[FLAG]);
        true
    }

    fn ir(&self) -> [i64; 3] {
        core::array::from_fn(|i| i64::from(self.data[9 + i] as i16))
    }

    fn vector(&self, select: usize) -> [i64; 3] {
        if select == 3 {
            return self.ir();
        }
        let xy = self.data[2 * select];
        [
            i64::from(xy as i16),
            i64::from((xy >> 16) as i16),
            i64::from(self.data[2 * select + 1] as i16),
        ]
    }

    fn matrix(&self, base: usize) -> [[i64; 3]; 3] {
        core::array::from_fn(|r| {
            core::array::from_fn(|c| {
                let i = r * 3 + c;
                i64::from((self.ctrl[base + i / 2] >> (16 * (i & 1))) as i16)
            })
        })
    }

    // Each partial matrix sum passes through a signed 44-bit accumulator.
    // Overflow can set FLAG even when a later term cancels the excess.
    fn mac44(&mut self, lane: usize, value: i64) -> i64 {
        if value >= 1 << 43 {
            self.ctrl[FLAG] |= 1 << (30 - lane);
        } else if value < -(1 << 43) {
            self.ctrl[FLAG] |= 1 << (27 - lane);
        }
        (value << 20) >> 20
    }

    fn dot(&mut self, lane: usize, bias: i64, row: [i64; 3], v: [i64; 3]) -> i64 {
        let mut acc = bias;
        for (m, x) in row.into_iter().zip(v) {
            acc = self.mac44(lane, acc + m * x);
        }
        acc
    }

    fn set_ir(&mut self, lane: usize, value: i32, lm: bool) {
        let clamped = value.clamp(if lm { 0 } else { -32768 }, 32767);
        if clamped != value {
            self.ctrl[FLAG] |= 1 << (24 - lane);
        }
        self.data[9 + lane] = clamped as u32;
    }

    fn set_mac_ir(&mut self, lane: usize, value: i64, shift: u32, lm: bool) {
        let mac = (self.mac44(lane, value) >> shift) as i32;
        self.data[25 + lane] = mac as u32;
        self.set_ir(lane, mac, lm);
    }
}

emu_common::state_fields!(Gte, data, ctrl);
