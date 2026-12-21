//! Word-stream VIF decoder. Bit and component state survive DMA tags and
//! field boundaries, including V3 packets that straddle quadwords.
use super::gif::Gif;
use cpu_r5900::vu::VuCore;
use gpu_hal::gs::Reference;

#[derive(Default)]
pub(super) struct Vif {
    #[cfg(feature = "ps2-metrics")]
    pub unpack_counts: [u64; 2],
    pub regs: [u32; 24],
    code: u32,
    left: u32,
    addr: usize,
    cycle: usize,
    packed: u128,
    bits: usize,
    pub irq: bool,
}
emu_common::state_fields!(Vif,regs,code,left,addr,cycle,packed,bits,irq;
 |v|v.bits<=96&&v.left<=262144&&v.addr<=1<<22&&v.cycle<=256);

impl Vif {
    fn cycle_lengths(&self) -> (usize, usize) {
        let cycle = self.regs[4] as usize;
        let length = |v: usize| (v.wrapping_sub(1) & 255) + 1;
        (length(cycle), length(cycle >> 8))
    }

    fn unpack_shape(&self) -> (usize, usize, usize) {
        let op = self.code >> 24;
        let n = ((op >> 2 & 3) + 1) as usize;
        let size = 32 >> (op & 3);
        let bits = if size == 4 { 16 } else { n * size };
        (n, size, bits)
    }

    fn micro_word<const C: usize>(&mut self, code: &mut [u8; C], word: u32) {
        let at = (self.addr % C) & !3;
        code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        self.addr += 4;
    }

    // Whole quadwords strictly inside an MPG or UNPACK packet. In fill
    // mode a row can be produced without consuming any source bits.
    pub fn payload_grants(&self) -> u32 {
        let op = self.code >> 24 & 127;
        if self.left == 0 || self.regs[0] & (1 << 10) != 0 {
            return 0;
        }
        if op == 0x4a {
            return (self.left - 1) / 4;
        }
        if op < 0x60 {
            return 0;
        }
        let (cl, wl) = self.cycle_lengths();
        if wl > cl {
            return 0;
        }
        let (_, _, need) = self.unpack_shape();
        // Leave at least one bit for the word that can raise VIS.
        (self.left * need as u32).saturating_sub(self.bits as u32 + 1) / 128
    }

    // Conservative footprint including the gaps of a skipping cycle.
    // payload_grants excludes fill mode and the packet boundary.
    pub fn unpack_range(&self, grants: u32) -> Option<(usize, usize)> {
        if self.code >> 24 & 127 < 0x60 || grants == 0 || grants > self.payload_grants() {
            return None;
        }
        let (cl, wl) = self.cycle_lengths();
        let rows = (self.bits + 128 * grants as usize) / self.unpack_shape().2;
        let gaps = (self.cycle + rows.saturating_sub(1)) / wl;
        Some((self.addr, rows + gaps * (cl - wl)))
    }

    // The packet continues after this quadword, so no new command,
    // interrupt or launch can occur between its four words.
    pub fn payload<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        gif: &mut Gif,
        gs: &mut Reference,
        data: u128,
    ) {
        if self.direct() {
            gif.push(gs, 2, self.packed | data << self.bits);
            self.packed = data.checked_shr(128 - self.bits as u32).unwrap_or(0);
            self.left -= 4;
        } else if self.code >> 24 & 127 == 0x4a {
            for i in 0..4 {
                self.micro_word(&mut v.code, (data >> (i * 32)) as u32);
            }
            self.left -= 4;
        } else if !self.unpack_packet(v, data) {
            for i in 0..4 {
                self.unpack(v, (data >> (i * 32)) as u32);
            }
        }
        self.regs[6] = self.left & 255;
    }

    // Consume a complete interior quadword, retaining the exact bit
    // residue. No row update, fill, mask, IRQ or command boundary may
    // occur here. CL > WL still advances the destination across gaps.
    fn unpack_packet<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        data: u128,
    ) -> bool {
        let op = self.code >> 24;
        if op & 16 != 0 || self.regs[5] & 3 != 0 {
            return false;
        }
        let (cl, wl) = self.cycle_lengths();
        let (_, _, need) = self.unpack_shape();
        if self.bits >= need || !matches!(op & 15, 4 | 5 | 8 | 12..=15) {
            return false;
        }
        let unsigned = self.code & 0x4000 != 0;
        let mut used = 0;
        while 128 - used + self.bits >= need {
            let f = self.packed | ((data >> used) << self.bits);
            used += need - self.bits;
            self.packed = 0;
            self.bits = 0;
            let xy = f as u64;
            let bytes = match op & 15 {
                12 => f.to_le_bytes(),
                8 => ((f & (u128::MAX >> 32)) | (f << 96)).to_le_bytes(),
                4 => (u128::from(xy) | u128::from(xy) << 64).to_le_bytes(),
                kind => {
                    let lanes: [u32; 4] = match kind {
                        5 | 13 => {
                            let word = if kind == 5 {
                                (xy as u32 as u64) * 0x100000001
                            } else {
                                xy
                            };
                            let half = [
                                word as u16,
                                (word >> 16) as u16,
                                (word >> 32) as u16,
                                (word >> 48) as u16,
                            ];
                            if unsigned {
                                half.map(u32::from)
                            } else {
                                half.map(|x| x as i16 as u32)
                            }
                        }
                        14 => {
                            let bytes = (xy as u32).to_le_bytes();
                            if unsigned {
                                bytes.map(u32::from)
                            } else {
                                bytes.map(|x| x as i8 as u32)
                            }
                        }
                        _ => [
                            (xy as u32 & 31) << 3,
                            (xy as u32 >> 5 & 31) << 3,
                            (xy as u32 >> 10 & 31) << 3,
                            (xy as u32 >> 15 & 1) << 7,
                        ],
                    };
                    let mut bytes = [0; 16];
                    for (dst, lane) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(lanes) {
                        *dst = lane.to_le_bytes();
                    }
                    bytes
                }
            };
            let at = self.addr * 16 % D;
            v.data[at..at + 16].copy_from_slice(&bytes);
            self.advance_unpack(cl, wl);
        }
        self.bits = 128 - used;
        self.packed = data.checked_shr(used as u32).unwrap_or(0);
        #[cfg(feature = "ps2-metrics")]
        {
            self.unpack_counts[1] += 4;
        }
        true
    }

    fn advance_unpack(&mut self, cl: usize, wl: usize) {
        self.left -= 1;
        self.addr += 1;
        self.cycle += 1;
        if self.cycle == wl {
            self.cycle = 0;
            self.addr += cl.saturating_sub(wl)
        }
    }

    // A DIRECT packet can straddle DMA quadwords. Inspect packed
    // addresses in the same order as the word decoder below.
    pub fn direct_grants(&self, gif: &Gif, limit: u32, read: impl Fn(u32) -> u128) -> u32 {
        if self.regs[0] & (1 << 10) != 0 || self.bits & 31 != 0 {
            return 0;
        }
        gif.local_words(2, limit.min(self.left.saturating_sub(1) / 4), |i| {
            let prior = if i == 0 {
                self.packed
            } else if self.bits == 0 {
                0
            } else {
                read(i - 1) >> (128 - self.bits)
            };
            let word = prior | read(i) << self.bits;
            Some((word >> 64) as u8 & 127)
        })
    }
    pub fn direct(&self) -> bool {
        self.left != 0 && matches!(self.code >> 24 & 127, 0x50 | 0x51)
    }
    pub fn waiting(&self, running: bool, gif: &Gif) -> bool {
        // VIS stalls the stream at the next word, including in the
        // middle of a DMA quadword, until the EE writes FBRST.STC.
        if self.regs[0] & (1 << 10) != 0 {
            return true;
        }
        self.left == 0
            && match self.code >> 24 & 127 {
                0x10 | 0x14 | 0x15 | 0x17 => running,
                0x11 => running || gif.flush_pending(false),
                0x13 => running || gif.flush_pending(true),
                _ => false,
            }
    }
    pub fn word<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        gif: &mut Gif,
        gs: &mut Reference,
        w: u32,
    ) {
        if self.left == 0 {
            self.code = w;
            self.regs[8] = w;
            let imm = w & 65535;
            let n = ((w >> 16 & 255).wrapping_sub(1) & 255) + 1;
            self.addr = 0;
            self.bits = 0;
            self.packed = 0;
            self.cycle = 0;
            match w >> 24 & 127 {
                1 => self.regs[4] = imm,
                2 => {
                    self.regs[12] = imm & 1023;
                    self.regs[14] = self.regs[13];
                    self.regs[0] &= !(1 << 7)
                }
                3 => self.regs[13] = imm & 1023,
                4 => self.regs[9] = imm & 1023,
                5 => self.regs[5] = imm & 3,
                6 => gif.mask = imm & 0x8000 != 0,
                7 => self.regs[3] = imm,
                0x14 | 0x15 | 0x17 => {
                    if super::debug_env("OBELISK_PS2_VU") {
                        let top = self.regs[14] as u16;
                        eprintln!(
                            "VIF launch {w:#010x} pc={:#x} running={} top={top:#x} data={:032x} vi={:04x?}",
                            v.pc,
                            v.running,
                            v.quad(top),
                            v.vi
                        );
                    }
                    v.itop = self.regs[9] as u16;
                    v.top = self.regs[14] as u16;
                    self.regs[15] = v.top as u32;
                    self.regs[10] = v.itop as u32;
                    self.regs[0] ^= 128;
                    self.regs[14] = (self.regs[13] & 1023)
                        + if self.regs[0] & 128 != 0 {
                            self.regs[12] & 1023
                        } else {
                            0
                        };
                    v.start(if w >> 24 & 127 == 0x17 {
                        v.pc
                    } else {
                        imm as u16
                    })
                }
                0x20 => self.left = 1,
                0x30 | 0x31 => self.left = 4,
                0x4a => {
                    self.addr = imm as usize * 8;
                    self.left = 2 * n
                }
                0x50 | 0x51 => self.left = if imm == 0 { 262144 } else { imm * 4 },
                0x60..=0x7f => {
                    self.addr = (imm & 1023) as usize
                        + if imm & 0x8000 != 0 {
                            self.regs[14] as usize & 1023
                        } else {
                            0
                        };
                    self.left = n
                }
                _ => (),
            }
        } else {
            let op = self.code >> 24 & 127;
            match op {
                0x20 => self.regs[7] = w,
                0x30 | 0x31 => {
                    self.regs[16 + (op as usize & 1) * 4 + (4 - self.left.min(4)) as usize] = w
                }
                0x4a => {
                    self.micro_word(&mut v.code, w);
                    #[cfg(feature = "ps2-debug")]
                    if self.left == 1 && super::debug_env("OBELISK_PS2_MPG") {
                        let first = (self.code as usize & 65535) % (C / 8);
                        let count = ((self.code as usize >> 16).wrapping_sub(1) & 255) + 1;
                        let pairs = v.code.as_chunks::<8>().0;
                        eprintln!("MPG bytes={C} first={first:#x} count={count}");
                        for i in 0..count {
                            let pc = (first + i) % pairs.len();
                            let pair = u64::from_le_bytes(pairs[pc]);
                            eprintln!("MPG {pc:03x} {pair:016x}");
                        }
                    }
                }
                0x50 | 0x51 => {
                    self.packed |= (w as u128) << self.bits;
                    self.bits += 32;
                    if self.bits == 128 {
                        gif.push(gs, 2, self.packed);
                        self.bits = 0;
                        self.packed = 0
                    }
                }
                0x60..=0x7f => {
                    self.unpack(v, w);
                    self.complete();
                    return;
                }
                _ => (),
            }
            self.left -= 1;
        }
        self.complete()
    }
    fn complete(&mut self) {
        self.regs[6] = self.left & 255;
        if self.left == 0 && self.code >> 31 != 0 && self.regs[2] & 1 == 0 {
            self.irq = true;
            self.regs[0] |= 1 << 11;
            // MARK can signal without stopping the following transfer.
            if self.code >> 24 & 127 != 7 {
                self.regs[0] |= 1 << 10;
            }
        }
    }
    fn unpack<const C: usize, const D: usize>(&mut self, v: &mut VuCore<C, D>, word: u32) {
        #[cfg(feature = "ps2-metrics")]
        {
            self.unpack_counts[0] += 1;
        }
        let op = self.code >> 24;
        let (n, size, need) = self.unpack_shape();
        let (cl, wl) = self.cycle_lengths();
        self.packed |= (word as u128) << self.bits;
        self.bits += 32;
        while self.left != 0 {
            let fill = self.cycle >= cl && wl > cl;
            if !fill && self.bits < need {
                break;
            }
            for lane in 0..4 {
                let mask = if op & 16 != 0 {
                    self.regs[7] >> (8 * self.cycle.min(3) + lane * 2) & 3
                } else {
                    0
                };
                if mask == 3 {
                    continue;
                }
                let row = self.regs[16 + lane];
                let value = if size == 4 {
                    if lane == 3 {
                        ((self.packed >> 15) & 1) as u32 * 128
                    } else {
                        ((self.packed >> (5 * lane)) as u32 & 31) << 3
                    }
                } else {
                    let value = (self.packed >> (size * (lane % n))) as u32;
                    if self.code & 0x4000 != 0 {
                        value & (u32::MAX >> (32 - size))
                    } else {
                        (((value << (32 - size)) as i32) >> (32 - size)) as u32
                    }
                };
                let value = match mask {
                    1 => row,
                    2 => self.regs[20 + self.cycle.min(3)],
                    _ if fill => row,
                    _ if self.regs[5] & 3 != 0 && size != 4 => {
                        let sum = row.wrapping_add(value);
                        if self.regs[5] & 3 == 2 {
                            self.regs[16 + lane] = sum
                        }
                        sum
                    }
                    _ => value,
                };
                let at = (self.addr * 16 + lane * 4) % D;
                v.data[at..at + 4].copy_from_slice(&value.to_le_bytes())
            }
            if !fill {
                self.packed = self.packed.checked_shr(need as u32).unwrap_or(0);
                self.bits -= need
            }
            self.advance_unpack(cl, wl);
        }
        if self.left == 0 {
            self.packed = 0;
            self.bits = 0
        }
    }
}

#[test]
fn unpack_handles_widths_masks_stride_and_fill() {
    let mut vif = Vif::default();
    let mut vu = cpu_r5900::Vu1::default();
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    for form in 0..16 {
        let mut send = |w| vif.word(&mut vu, &mut gif, &mut gs, w);
        send(0x60014000 | form << 24);
        let count = (form >> 2) + 1;
        let width = 32u32 >> (form & 3);
        let words = if width == 4 {
            1
        } else {
            (count * width).div_ceil(32)
        };
        for _ in 0..words {
            send(u32::MAX);
        }
        let expected = if width == 4 {
            [248, 248, 248, 128]
        } else {
            [u32::MAX >> (32 - width); 4]
        };
        assert_eq!(
            vu.quad(0),
            expected
                .iter()
                .rev()
                .fold(0u128, |v, &x| v << 32 | x as u128)
        );
        assert_eq!(vif.left, 0);
    }
    vu.data.fill(0);
    for w in [0x01000102, 0x62020000, 0x80ff] {
        vif.word(&mut vu, &mut gif, &mut gs, w)
    }
    assert_eq!(vu.quad(0), u128::MAX);
    assert_eq!(vu.quad(1), 0);
    assert_eq!(vu.quad(2) as u32, 0xffffff80);
    for w in [
        0x01000201, 0x30000000, 1, 2, 3, 4, 0x20000000, 0x000000c4, 0x70020000, 9,
    ] {
        vif.word(&mut vu, &mut gif, &mut gs, w)
    }
    assert_eq!(vu.quad(0), 0xffffffff_00000009_00000002_00000009);
    assert_eq!(vu.quad(1), 0x00000004_00000003_00000002_00000001);
}

#[test]
fn payload_grants_match_single_words_through_partial_packets() {
    use emu_common::state::{State, Stream};
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    // V3 data may be split across quadwords. Exercise all widths,
    // masking, row updates, strided writes and wrapping MPG uploads.
    for op in (0x60..=0x7f).chain([0x4a]) {
        for (mode, flag) in [(2, 0), (0, 0), (0, 0x4000)] {
            for prefix in 0..4 {
                let mut a = Vif::default();
                let mut b = Vif::default();
                let mut va = cpu_r5900::Vu1::default();
                let mut vb = cpu_r5900::Vu1::default();
                for (v, vu) in [(&mut a, &mut va), (&mut b, &mut vb)] {
                    v.regs[4] = 0x0203;
                    v.regs[5] = mode;
                    v.regs[7] = 0xe41b00e4;
                    v.word(vu, &mut gif, &mut gs, op << 24 | 0x808007ff | flag);
                    for i in 0..prefix {
                        v.word(vu, &mut gif, &mut gs, 0xabcdef00 + i);
                    }
                }
                let n = a.payload_grants();
                assert!(n > 0);
                for i in 0..n {
                    let word = 0x7f33cc55_39ca80f5_11223344_d098bcefu128 + u128::from(i);
                    a.payload(&mut va, &mut gif, &mut gs, word);
                    for j in 0..4 {
                        b.word(&mut vb, &mut gif, &mut gs, (word >> (j * 32)) as u32);
                    }
                    assert_eq!(a.payload_grants(), n - i - 1);
                    assert!(!b.irq);
                }
                let snapshot = |v: &mut Vif| {
                    let mut bytes = [0; 256];
                    v.state(&mut Stream::Write(&mut bytes)).unwrap();
                    bytes
                };
                assert_eq!(snapshot(&mut a), snapshot(&mut b));
                assert!(va.data == vb.data && va.code == vb.code);
                // The last partial or full quadword must retire normally.
                for _ in 0..4 {
                    if a.irq {
                        break;
                    }
                    a.word(&mut va, &mut gif, &mut gs, 0);
                }
                assert!(a.irq);
            }
        }
    }
}
