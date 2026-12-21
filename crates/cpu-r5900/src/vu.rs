//! Vector arithmetic shared by COP2 macro mode and microprogram execution.
//! Micro addresses count instruction pairs, data addresses count quadwords.
use crate::float::{pack, sqrt, unpack};
use emu_common::state::{InvalidState, Result as StateResult, State, Stream};

pub type Vu0 = VuCore<4096, 4096>;
pub type Vu1 = VuCore<16384, 16384>;
#[derive(Clone, Copy, Default)]
struct Flags {
    mac: u16,
    status: u16,
    clip: u32,
}
emu_common::state_fields!(Flags, mac, status, clip);

// Only the two instruction words determine register dependencies. Compare
// both on every hit so MPG, EE writes and state loads need no invalidation.
#[derive(Clone, Copy, Default)]
struct Access {
    read: u128,
    write: u128,
    pair: u64,
    lower: u8,
    discard: bool,
    local: bool,
    branch: bool,
    vi_write: u16,
}

impl Access {
    fn decode(pair: u64) -> Self {
        let (read, upper, lower) = vector_accesses((pair >> 32) as u32, pair as u32);
        // A paired upper write wins for the whole register, including
        // disjoint masks. Other lower effects (e.g. address updates) remain.
        let discard = upper.0 != 0 && upper.0 == lower.0;
        let write = fields(upper.0, upper.1) | if discard { 0 } else { fields(lower.0, lower.1) };
        // Only known local pairs can extend a VIF wait. Exclude E,
        // XGKICK and reserved encodings even in a delay slot.
        let hi = (pair >> 32) as u32;
        let lo = pair as u32;
        let vi = if hi >> 31 != 0 {
            Some(0)
        } else {
            local_vi_write(lo)
        };
        let local = hi & (1 << 30) == 0
            && (hi & 63 < 48 || hi & 63 >= 60 && special(hi) < 48)
            && vi.is_some();
        Self {
            read,
            vi_write: vi.unwrap_or(0),
            local,
            branch: hi >> 31 == 0 && (0x20..=0x2f).contains(&(lo >> 25)),
            write: write & !15,
            pair,
            lower: lower.0 as u8,
            discard,
        }
    }
}

// Return the possible integer destination of a local lower instruction
// as a bit mask. Unknown instructions and XGKICK end the lookahead.
// VI00 is constant, including after a load or a link to register zero.
fn local_vi_write(lo: u32) -> Option<u16> {
    let dest = match lo >> 25 {
        0 | 1 | 5 | 0x11 | 0x15 | 0x20 | 0x24 | 0x28 | 0x29 | 0x2c..=0x2f => 0,
        0x10 | 0x12 | 0x13 => 1, // FCEQ, FCAND, FCOR
        4 | 8 | 9 | 0x14 | 0x16..=0x18 | 0x1a..=0x1c | 0x21 | 0x25 => lo >> 16,
        0x40 if lo & 63 >= 60 => match special(lo) {
            0x34 | 0x36 => lo >> 11, // LQI, LQD update Is
            0x35 | 0x37 | 0x3c | 0x3e | 0x68 | 0x69 => lo >> 16,
            0x30 | 0x31 | 0x38..=0x3b | 0x3d | 0x3f..=0x43 | 0x64 => 0,
            0x70..=0x73 | 0x76 | 0x78..=0x7a => 0, // EFU writes P
            _ => return None,
        },
        0x40 => match lo & 63 {
            0x32 => lo >> 16,
            0x30 | 0x31 | 0x34 | 0x35 => lo >> 6,
            _ => return None,
        },
        _ => return None,
    };
    Some((1 << (dest & 15)) & !1)
}

/// Direct-mapped microinstruction dependency cache. It holds no guest
/// state, and only the accelerated step consults it.
pub struct PairCache<const N: usize>([Access; N]);
pub type AccessCache = PairCache<512>;
impl<const N: usize> Default for PairCache<N> {
    fn default() -> Self {
        // The all-zero pair has empty masks and VF00 as both destinations.
        assert!(N.is_power_of_two());
        Self([Access::decode(0); N])
    }
}

pub struct VuCore<const C: usize, const D: usize> {
    pub code: [u8; C],
    pub data: [u8; D],
    pub vf: [[u32; 4]; 32],
    pub vi: [u16; 16],
    pub acc: [u32; 4],
    pub q: u32,
    pub i: u32,
    pub p: u32,
    pub r: u32,
    pub mac: u16,
    pub status: u16,
    pub clip: u32,
    pub running: bool,
    pub pc: u16,
    cmsar0: u16,
    pub top: u16,
    pub itop: u16,
    branch: Option<u16>,
    end: bool,
    division: Option<(u8, u32)>,
    // The lower flag checks see the result from four cycles earlier.
    head: usize,
    flag_pipe: [Flags; 3],
    m_bit: bool,
    // One nibble per VF register. Results issued in the preceding three
    // cycles are not yet readable. VF00 is never pending.
    pending: [u128; 3],
}
impl<const C: usize, const D: usize> State for VuCore<C, D> {
    fn state(&mut self, s: &mut Stream<'_>) -> StateResult {
        s.bytes(&mut self.code)?;
        s.bytes(&mut self.data)?;
        self.vf.state(s)?;
        self.vi.state(s)?;
        self.acc.state(s)?;
        self.q.state(s)?;
        self.i.state(s)?;
        self.p.state(s)?;
        self.r.state(s)?;
        self.mac.state(s)?;
        self.status.state(s)?;
        self.clip.state(s)?;
        self.running.state(s)?;
        self.pc.state(s)?;
        self.cmsar0.state(s)?;
        self.top.state(s)?;
        self.itop.state(s)?;
        self.branch.state(s)?;
        self.end.state(s)?;
        self.division.state(s)?;
        if self.running {
            // The stream always runs oldest first, including mid-stall
            // saves. No host cursor is serialized.
            self.canonicalize();
            self.flag_pipe.state(s)?;
            // Older running snapshots store only M (0 or 1) here.
            let mut flags = 2 | u8::from(self.m_bit);
            flags.state(s)?;
            self.m_bit = flags & 1 != 0;
            match flags {
                0 | 1 => self.pending = [0; 3],
                2 | 3 => self.pending.state(s)?,
                _ => return Err(InvalidState),
            }
            if self.pending.iter().any(|v| v & 15 != 0) {
                return Err(InvalidState);
            }
        }
        if self.vi[0] != 0 || self.vf[0] != ZERO {
            return Err(InvalidState);
        }
        Ok(())
    }
}
const ZERO: [u32; 4] = [0, 0, 0, 0x3f800000];
impl<const C: usize, const D: usize> Default for VuCore<C, D> {
    fn default() -> Self {
        let mut vf = [[0; 4]; 32];
        vf[0] = ZERO;
        Self {
            code: [0; C],
            data: [0; D],
            vf,
            vi: [0; 16],
            acc: [0; 4],
            q: 0,
            i: 0,
            p: 0,
            r: ZERO[3],
            mac: 0,
            status: 0,
            clip: 0,
            running: false,
            pc: 0,
            cmsar0: 0,
            top: 0,
            itop: 0,
            branch: None,
            end: false,
            division: None,
            head: 0,
            flag_pipe: [Flags::default(); 3],
            m_bit: false,
            pending: [0; 3],
        }
    }
}

impl<const C: usize, const D: usize> VuCore<C, D> {
    fn flags(&self) -> Flags {
        Flags {
            mac: self.mac,
            status: self.status,
            clip: self.clip,
        }
    }
    pub fn start(&mut self, pc: u16) {
        // A stopped microprogram has drained the flag pipeline.
        self.head = 0;
        self.flag_pipe = [self.flags(); 3];
        self.pending = [0; 3];
        self.m_bit = false;
        self.pc = pc;
        self.running = true;
        self.end = false;
        self.branch = None;
    }
    pub fn vector(&self, r: usize) -> u128 {
        self.vf[r]
            .iter()
            .rev()
            .fold(0, |acc, x| acc << 32 | *x as u128)
    }
    pub fn set_vector(&mut self, r: usize, v: u128) {
        if r != 0 {
            self.vf[r] = core::array::from_fn(|j| (v >> (32 * j)) as u32)
        }
    }
    pub fn control(&self, r: usize) -> u32 {
        match r {
            0..=15 => self.vi[r] as u32,
            16 => self.status as u32,
            17 => self.mac as u32,
            18 => self.clip,
            20 => self.r,
            21 => self.i,
            22 => self.q,
            26 => self.pc as u32,
            27 => self.cmsar0 as u32,
            29 => self.running as u32,
            _ => 0,
        }
    }
    pub fn set_control(&mut self, r: usize, v: u32) {
        match r {
            1..=15 => self.vi[r] = v as u16,
            16 => self.status = v as u16,
            18 => self.clip = v & 0xffffff,
            20 => self.r = v & 0x7fffff | ZERO[3],
            21 => self.i = v,
            22 => self.q = v,
            // CTC2 to CMSAR0 only selects the entry point. VCALLMSR
            // launches it independently of the stopped micro PC (TPC).
            27 => self.cmsar0 = v as u16,
            _ => (),
        }
    }
    /// A VCALLMS occupies the execution unit. Interlocked writes can
    /// proceed early when a microinstruction grants access with M.
    pub(crate) fn interlocked(&self, word: u32) -> bool {
        self.running
            && match word >> 21 & 31 {
                1 | 2 => word & 1 != 0,                // QMFC2.I, CFC2.I
                5 | 6 => word & 1 != 0 && !self.m_bit, // QMTC2.I, CTC2.I
                16..=31 => true,                       // Macro arithmetic or another launch
                _ => false,
            }
    }
    pub fn macro_op(&mut self, w: u32) -> Result<(), u8> {
        match w & 63 {
            0x38 => self.start((w >> 6 & 0x7fff) as u16),
            0x39 => self.start(self.cmsar0),
            0x30..=0x35 => {
                self.lower::<false>(w & 0x1ffffff | 0x80000000, self.flags(), &mut [0; 4])?;
            }
            60..=63 if special(w) >= 0x30 => {
                self.lower::<false>(w & 0x1ffffff | 0x80000000, self.flags(), &mut [0; 4])?;
                if let Some((_, q)) = self.division.take() {
                    self.q = q
                }
            }
            _ => self.upper::<true>(w)?,
        }
        self.vi[0] = 0;
        self.vf[0] = ZERO;
        Ok(())
    }
    fn upper<const FAST: bool>(&mut self, w: u32) -> Result<(), u8> {
        let s = self.vf[(w >> 11 & 31) as usize];
        let t = (w >> 16 & 31) as usize;
        let b = self.vf[t];
        let op = w & 63;
        let sub = special(w);
        let mut d = (w >> 6 & 31) as usize;
        let mut acc = false;
        let mut f = op;
        if op >= 60 {
            match sub {
                0x2f => return Ok(()),
                0x1f => {
                    let z = unpack(b[3]).abs();
                    let mut flags = 0;
                    for (l, x) in s[..3].iter().enumerate() {
                        let a = unpack(*x);
                        flags |= (u32::from(a > z) | u32::from(a < -z) << 1) << (l * 2)
                    }
                    self.clip = (self.clip << 6 | flags) & 0xffffff;
                    return Ok(());
                }
                0x10..=0x17 | 0x1d => d = t,
                _ => {
                    acc = true;
                    f = sub
                }
            }
        }
        // XYZ and XYZW can convert all four lanes together. Preserve W
        // for XYZ, including when the source aliases the destination.
        if FAST && w >> 21 & 15 >= 14 {
            if op >= 60 && !acc {
                if d != 0 {
                    let shift = [0, 4, 12, 15][(sub & 3) as usize];
                    let scale = (1u32 << shift) as f64;
                    let mut output = match sub {
                        0x10..=0x13 => s.map(|x| pack(x as i32 as f64 / scale)),
                        0x14..=0x17 => s.map(|x| (unpack(x) * scale) as i32 as u32),
                        _ => s.map(|x| x & 0x7fffffff),
                    };
                    if w & (1 << 21) == 0 {
                        output[3] = self.vf[d][3];
                    }
                    self.vf[d] = output;
                }
                return Ok(());
            }
            // Select the original bits after the comparison. Ties pick
            // the right operand even for distinct encodings of zero.
            if op < 60 && matches!(f, 0x10..=0x17 | 0x1d | 0x1f | 0x2b | 0x2f) {
                if d != 0 {
                    let y = match f {
                        0x10..=0x17 => [b[(f & 3) as usize]; 4],
                        0x1d | 0x1f => [self.i; 4],
                        _ => b,
                    };
                    let mut result = if matches!(f, 0x10..=0x13 | 0x1d | 0x2b) {
                        core::array::from_fn(|i| {
                            if unpack(s[i]) > unpack(y[i]) {
                                s[i]
                            } else {
                                y[i]
                            }
                        })
                    } else {
                        core::array::from_fn(|i| {
                            if unpack(s[i]) < unpack(y[i]) {
                                s[i]
                            } else {
                                y[i]
                            }
                        })
                    };
                    if w & (1 << 21) == 0 {
                        result[3] = self.vf[d][3];
                    }
                    self.vf[d] = result;
                }
                return Ok(());
            }
        }
        // Arithmetic also writes MAC and STATUS for the enabled lanes.
        if FAST
            && (op < 60 || acc)
            && let Some((mut value, mut mac)) = arithmetic(f, s, b, self.q, self.i, self.acc, acc)
        {
            let mask = w >> 21 & 15;
            if mask == 14 {
                value[3] = if acc { self.acc[3] } else { self.vf[d][3] };
                mac &= 0xeeee;
            } else if mask != 15 {
                let old = if acc { self.acc } else { self.vf[d] };
                for lane in 0..4 {
                    if mask & (8 >> lane) == 0 {
                        value[lane] = old[lane];
                    }
                }
                // Every flag nibble uses the same WZYX enable bits.
                mac &= mask as u16 * 0x1111;
            }
            if acc {
                self.acc = value;
            } else if d != 0 {
                self.vf[d] = value;
            }
            self.set_mac(mac);
            return Ok(());
        }
        let mut mac = 0;
        for lane in 0..4 {
            if w & (1 << (24 - lane)) == 0 {
                continue;
            }
            let a = unpack(s[lane]);
            let rhs = match f {
                0..=0x1b => b[(f & 3) as usize],
                0x1c | 0x20 | 0x21 | 0x24 | 0x25 => self.q,
                0x1d..=0x1f | 0x22 | 0x23 | 0x26 | 0x27 => self.i,
                _ => b[lane],
            };
            let y = unpack(rhs);
            let old = unpack(self.acc[lane]);
            let value = if op >= 60 && !acc {
                let scale = (1u32 << [0, 4, 12, 15][(sub & 3) as usize]) as f64;
                match sub {
                    0x10..=0x13 => pack(s[lane] as i32 as f64 / scale),
                    0x14..=0x17 => (a * scale) as i32 as u32,
                    _ => s[lane] & 0x7fffffff,
                }
            } else if matches!(f, 0x10..=0x13 | 0x1d | 0x2b) {
                // MAX and MINI select an operand. Packing the numeric
                // result would erase exponent-zero GIF descriptors.
                if a > y { s[lane] } else { rhs }
            } else if matches!(f, 0x14..=0x17 | 0x1f | 0x2f) {
                if a < y { s[lane] } else { rhs }
            } else {
                let v = match f {
                    0..=3 | 0x20 | 0x22 | 0x28 => a + y,
                    4..=7 | 0x24 | 0x26 | 0x2c => a - y,
                    8..=11 | 0x21 | 0x23 | 0x29 => old + a * y,
                    12..=15 | 0x25 | 0x27 | 0x2d => old - a * y,
                    0x18..=0x1c | 0x1e | 0x2a => a * y,
                    0x2e => {
                        let p = unpack(s[(lane + 1) % 3]) * unpack(b[(lane + 2) % 3]);
                        if acc { p } else { old - p }
                    }
                    _ => return Err(10),
                };
                let bits = pack(v);
                let flags = u16::from(bits << 1 == 0)
                    | ((bits >> 31) as u16) << 4
                    | u16::from(v != 0. && bits << 1 == 0) << 8
                    | u16::from(v.abs() > unpack(0x7fffffff)) << 12;
                mac |= flags << (3 - lane);
                bits
            };
            if acc {
                self.acc[lane] = value
            } else if d != 0 {
                self.vf[d][lane] = value
            }
        }
        // Conversions, ABS, MAX and MINI leave MAC and STATUS intact.
        if op >= 60 && !acc || matches!(f, 0x10..=0x17 | 0x1d | 0x1f | 0x2b | 0x2f) {
            return Ok(());
        }
        self.set_mac(mac);
        Ok(())
    }
    fn set_mac(&mut self, mac: u16) {
        self.mac = mac;
        let flags = (0..4).fold(0, |a, i| a | (u16::from((mac >> (i * 4)) & 15 != 0) << i));
        self.status = (self.status & !15) | flags | (flags << 6);
    }
    pub fn quad(&self, n: u16) -> u128 {
        let addr = n as usize * 16 % D;
        u128::from_le_bytes(self.data[addr..addr + 16].try_into().unwrap())
    }
    fn lower<const FAST: bool>(
        &mut self,
        w: u32,
        visible: Flags,
        out: &mut [u32; 4],
    ) -> Result<Option<u16>, u8> {
        let op = w >> 25;
        let s = (w >> 11 & 31) as usize;
        let t = (w >> 16 & 31) as usize;
        let d = (w >> 6 & 15) as usize;
        let a = self.vi[s & 15];
        let b = self.vi[t & 15];
        let imm = ((w << 21) as i32 >> 21) as u16;
        let sub = special(w);
        let ext = op == 0x40 && w & 63 >= 60;
        let lanes = w >> 21 & 15;
        let fs = (w >> 21 & 3) as usize;
        let ft = (w >> 23 & 3) as usize;
        if op <= 1 || ext && (0x34..=0x37).contains(&sub) {
            let store = if ext { sub & 1 != 0 } else { op & 1 != 0 };
            let base = if store { t } else { s } & 15;
            let reg = if store { s } else { t };
            let addr = if ext {
                if sub >= 0x36 {
                    self.vi[base] = self.vi[base].wrapping_sub(1)
                }
                let pos = self.vi[base];
                if sub < 0x36 {
                    self.vi[base] = pos.wrapping_add(1)
                }
                pos
            } else {
                self.vi[base].wrapping_add(imm)
            };
            if FAST && lanes == 15 {
                // Load or store an entire quadword. Keep byte order explicit
                // and leave partial masks to the individual lane path.
                let at = addr as usize * 16 % D;
                let words = self.data[at..at + 16].as_chunks_mut::<4>().0;
                if store {
                    words.copy_from_slice(&self.vf[reg].map(u32::to_le_bytes));
                } else {
                    *out = core::array::from_fn(|i| u32::from_le_bytes(words[i]));
                }
                return Ok(None);
            }
            for l in 0..4 {
                if lanes & (8 >> l) == 0 {
                    continue;
                }
                let i = addr as usize * 16 % D + 4 * l;
                let word = &mut self.data[i..i + 4];
                if store {
                    word.copy_from_slice(&self.vf[reg][l].to_le_bytes())
                } else {
                    (if FAST { &mut *out } else { &mut self.vf[reg] })[l] =
                        u32::from_le_bytes(word.try_into().unwrap())
                }
            }
        } else if matches!(op, 4 | 5) || ext && matches!(sub, 0x3e | 0x3f) {
            for l in 0..4 {
                if lanes & (8 >> l) == 0 {
                    continue;
                }
                let i = a.wrapping_add(if ext { 0 } else { imm }) as usize * 16 % D + 4 * l;
                if op == 5 || ext && sub == 0x3f {
                    self.data[i..i + 4].copy_from_slice(&(b as u32).to_le_bytes())
                } else {
                    self.vi[t & 15] = u16::from_le_bytes([self.data[i], self.data[i + 1]])
                }
            }
        } else if ext {
            match sub {
                0x30 | 0x31 | 0x3d | 0x40 | 0x41 | 0x64 => {
                    if sub == 0x40 {
                        self.r = ZERO[3]
                            | ((self.r << 1 | ((self.r >> 4 ^ self.r >> 22) & 1)) & 0x7fffff)
                    }
                    let src = self.vf[s];
                    for l in 0..4 {
                        if lanes & (8 >> l) != 0 {
                            (if FAST { &mut *out } else { &mut self.vf[t] })[l] = match sub {
                                0x30 => src[l],
                                0x31 => src[(l + 1) & 3],
                                0x3d => a as i16 as u32,
                                0x64 => self.p,
                                _ => self.r,
                            }
                        }
                    }
                }
                0x38..=0x3a => {
                    let x = unpack(self.vf[s][fs]);
                    let y = unpack(self.vf[t][ft]);
                    let q = match sub {
                        0x38 => x / y,
                        0x39 => sqrt(y),
                        _ => x / sqrt(y),
                    };
                    self.division = Some((if sub == 0x3a { 13 } else { 7 }, pack(q)))
                }
                0x3b => (),
                0x3c => self.vi[t & 15] = self.vf[s][fs] as u16,
                0x42 | 0x43 => {
                    self.r = ZERO[3]
                        | ((self.vf[s][fs] ^ if sub == 0x43 { self.r } else { 0 }) & 0x7fffff)
                }
                0x68 => self.vi[t & 15] = self.top,
                0x69 => self.vi[t & 15] = self.itop,
                0x6c => return Ok(Some(a)),
                0x70..=0x73 | 0x76 | 0x78..=0x7b => {
                    let v = self.vf[s].map(unpack);
                    let sum = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
                    self.p = pack(match sub {
                        0x70 => sum,
                        0x71 => 1. / sum,
                        0x72 => sqrt(sum),
                        0x73 => 1. / sqrt(sum),
                        0x76 => v.iter().sum(),
                        0x78 => sqrt(v[fs]),
                        0x79 => 1. / sqrt(v[fs]),
                        0x7a => 1. / v[fs],
                        _ => unpack(self.p),
                    })
                }
                _ => return Err(10),
            }
        } else {
            match op {
                8 | 9 => {
                    let n = ((w >> 10 & 0x7800) | (w & 2047)) as u16;
                    self.vi[t & 15] = if op == 8 {
                        a.wrapping_add(n)
                    } else {
                        a.wrapping_sub(n)
                    }
                }
                0x10 => self.vi[1] = u16::from(visible.clip == w & 0xffffff),
                0x11 => self.clip = w & 0xffffff,
                0x12 => self.vi[1] = u16::from(visible.clip & w & 0xffffff != 0),
                0x13 => self.vi[1] = u16::from((visible.clip | w) & 0xffffff == 0xffffff),
                0x14..=0x17 => {
                    // VU User's Manual pp. 152–155. Imm12 is split across
                    // bit 21 and bits 10..0. FSSET updates only DS..ZS.
                    let mask = ((w >> 10 & 0x800) | (w & 0x7ff)) as u16;
                    let flags = visible.status & 0xfff;
                    match op {
                        0x14 => self.vi[t & 15] = u16::from(flags == mask),
                        0x15 => self.status = (self.status & 63) | (mask & 0xfc0),
                        0x16 => self.vi[t & 15] = flags & mask,
                        _ => self.vi[t & 15] = flags | mask,
                    }
                }
                0x18 => self.vi[t & 15] = u16::from(a == visible.mac),
                0x1a => self.vi[t & 15] = a & visible.mac,
                0x1b => self.vi[t & 15] = a | visible.mac,
                0x1c => self.vi[t & 15] = visible.clip as u16 & 4095,
                0x20 | 0x21 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2c..=0x2f => {
                    let target = branch_target(w, self.pc, a, b);
                    if op == 0x21 || op == 0x25 {
                        self.vi[t & 15] = self.pc.wrapping_add(1)
                    }
                    self.branch = target;
                }
                0x40 => match w & 63 {
                    0x30 => self.vi[d] = a.wrapping_add(b),
                    0x31 => self.vi[d] = a.wrapping_sub(b),
                    0x32 => self.vi[t & 15] = a.wrapping_add(((w << 21) as i32 >> 27) as u16),
                    0x34 => self.vi[d] = a & b,
                    0x35 => self.vi[d] = a | b,
                    _ => return Err(10),
                },
                _ => return Err(10),
            }
        }
        Ok(None)
    }
    /// A busy PATH1 blocks another kick, while ordinary microinstructions
    /// may run alongside the current transfer. An immediate is not an opcode.
    pub fn next_is_kick(&self) -> bool {
        let at = self.pc as usize * 8 % C;
        let lo = u32::from_le_bytes(self.code[at..at + 4].try_into().unwrap());
        self.code[at + 7] & 128 == 0 && lo >> 25 == 0x40 && lo & 0x7ff == 0x6fc
    }
    /// Returns an XGKICK data address to the board, which owns GIF arbitration.
    pub fn step_scalar(&mut self) -> Result<Option<u16>, u8> {
        self.canonicalize();
        self.step_pair::<false>(|_, pair| Access::decode(pair))
    }

    /// Cycles during which this running microprogram cannot release
    /// a waiting VIF or initiate a GIF transfer. A data hazard can only
    /// lengthen the interval. Code must stay unchanged during the grant.
    pub fn local_cycles<const N: usize>(&self, cache: &PairCache<N>, limit: u32) -> u32 {
        self.local_prefix(cache, limit, |_, _| true)
    }

    /// VIF1 writes a wrapped interval of data quadwords. Check both reads
    /// and writes, stopping before the first unproven address. In particular
    /// a modified base VI cannot be resolved using its value at entry.
    pub fn unpack_cycles<const N: usize>(
        &self,
        cache: &PairCache<N>,
        limit: u32,
        start: usize,
        len: usize,
    ) -> u32 {
        self.local_prefix(cache, limit, |entry, modified| {
            if entry.pair >> 63 != 0 {
                return true;
            }
            let lo = entry.pair as u32;
            let op = lo >> 25;
            let ext = op == 0x40 && lo & 63 >= 60;
            let sub = special(lo);
            let imm = ((lo << 21) as i32 >> 21) as u16;
            let (base, offset) = match op {
                0 | 4 | 5 => (lo >> 11, imm),
                1 => (lo >> 16, imm),
                _ if ext && (0x34..=0x37).contains(&sub) => (
                    if sub & 1 == 0 { lo >> 11 } else { lo >> 16 },
                    if sub >= 0x36 { u16::MAX } else { 0 },
                ),
                _ if ext && matches!(sub, 0x3e | 0x3f) => (lo >> 11, 0),
                _ => return true,
            };
            let reg = (base & 15) as usize;
            let addr = self.vi[reg].wrapping_add(offset) as usize;
            let size = D / 16;
            modified & (1 << reg) == 0 && (addr % size + size - start % size) % size >= len
        })
    }

    #[inline]
    fn local_prefix<const N: usize>(
        &self,
        cache: &PairCache<N>,
        limit: u32,
        safe: impl Fn(&Access, u16) -> bool,
    ) -> u32 {
        if !self.running || self.end || limit == 0 {
            return 0;
        }
        let pairs = self.code.as_chunks::<8>().0;
        let mut index = self.pc as usize % pairs.len();
        let verified = |index: usize| {
            let entry = &cache.0[index % N];
            (entry.local && entry.pair == u64::from_le_bytes(pairs[index])).then_some(entry)
        };
        let mut n = 0;
        // A preceding pair may change a branch operand. Track writes
        // along the verified path, including link registers and slots.
        let mut modified = 0;
        if let Some(target) = self.branch {
            // This slot already has a latched destination. A nested
            // branch could redirect again, so stop at the slot itself.
            let Some(slot) = verified(index) else {
                return 0;
            };
            if !safe(slot, modified) {
                return 0;
            }
            if slot.branch {
                return 1;
            }
            n = 1;
            modified |= slot.vi_write;
            index = target as usize % pairs.len();
        }
        while n < limit && index < pairs.len() {
            let Some(entry) = verified(index) else { break };
            if !safe(entry, modified) {
                break;
            }
            n += 1;
            index += 1;
            if entry.branch {
                if n == limit || index == pairs.len() {
                    break;
                }
                let Some(slot) = verified(index) else { break };
                if !safe(slot, modified | entry.vi_write) {
                    break;
                }
                n += 1;
                if slot.branch {
                    break;
                }
                let lo = entry.pair as u32;
                let op = lo >> 25;
                let rs = (lo >> 11 & 15) as usize;
                let rt = (lo >> 16 & 15) as usize;
                let sources = match op {
                    0x20 | 0x21 => 0,
                    0x28 | 0x29 => (1 << rs) | (1 << rt),
                    _ => 1 << rs,
                };
                if modified & sources != 0 {
                    break;
                }
                // The lower op reads both operands before writing its
                // link. Fall through past the slot if the test fails.
                index = branch_target(lo, index as u16, self.vi[rs], self.vi[rt])
                    .map_or(index + 1, usize::from)
                    % pairs.len();
                modified |= slot.vi_write;
            }
            modified |= entry.vi_write;
        }
        n
    }

    /// Issue only pairs that leave VIF blocked. Unlike static lookahead
    /// this follows the actual branch operands, pipeline stalls and slots.
    /// Stop before E, XGKICK, an unknown opcode or a latched end.
    pub fn run_local<const N: usize>(&mut self, cache: &mut PairCache<N>, limit: u32) -> u32 {
        let mut used = 0;
        while used < limit && self.running && !self.end {
            let index = self.pc as usize % (C / 8);
            let pair = u64::from_le_bytes(self.code.as_chunks::<8>().0[index]);
            let entry = &mut cache.0[index % N];
            if entry.pair != pair {
                *entry = Access::decode(pair);
            }
            if !entry.local {
                break;
            }
            let event = self.step_pair::<true>(|_, _| *entry);
            debug_assert_eq!(event, Ok(None));
            used += 1;
        }
        used
    }

    /// Issue one cycle with cached register masks. Pipeline contents,
    /// operands, branch targets and flags are always read live.
    pub fn step_cached<const N: usize>(
        &mut self,
        cache: &mut PairCache<N>,
    ) -> Result<Option<u16>, u8> {
        self.run_cached(cache, 1).1
    }

    /// Issue until the cycle limit, an XGKICK, an exception, or
    /// microprogram end. A stalled pipeline still consumes one cycle.
    pub fn run_cached<const N: usize>(
        &mut self,
        cache: &mut PairCache<N>,
        limit: u32,
    ) -> (u32, Result<Option<u16>, u8>) {
        let mut elapsed = 0;
        while elapsed < limit && self.running {
            let event = self.step_pair::<true>(|index, pair| {
                let entry = &mut cache.0[index % N];
                if entry.pair != pair {
                    *entry = Access::decode(pair);
                }
                *entry
            });
            elapsed += 1;
            if event != Ok(None) {
                return (elapsed, event);
            }
        }
        (elapsed, Ok(None))
    }

    #[inline(always)]
    fn canonicalize(&mut self) {
        self.flag_pipe.rotate_left(self.head);
        self.pending.rotate_left(self.head);
        self.head = 0;
    }

    fn step_pair<const FAST: bool>(
        &mut self,
        decode: impl FnOnce(usize, u64) -> Access,
    ) -> Result<Option<u16>, u8> {
        if !self.running {
            return Ok(None);
        }
        // Advance on WAITQ stalls too. At issue the newest result is
        // from cycle N-1, so three more stages expose N-4 to the lower op.
        let slot = self.head;
        let visible = self.flag_pipe[slot];
        let [a, b, c] = self.pending;
        let write_slot = if FAST {
            self.head = if slot == 2 { 0 } else { slot + 1 };
            slot
        } else {
            self.flag_pipe.rotate_left(1);
            self.pending.rotate_left(1);
            2
        };
        self.flag_pipe[write_slot] = self.flags();
        self.pending[write_slot] = 0;
        let at = self.pc as usize * 8 % C;
        let pair = u64::from_le_bytes(self.code[at..at + 8].try_into().unwrap());
        let lo = pair as u32;
        let hi = (pair >> 32) as u32;

        if let Some((n, q)) = self.division {
            if n <= 1 {
                self.q = q;
                self.division = None
            } else {
                self.division = Some((n - 1, q));
                if hi >> 31 == 0
                    && lo >> 25 == 0x40
                    && lo & 63 >= 60
                    && (0x38..=0x3b).contains(&special(lo))
                {
                    return Ok(None);
                }
            }
        }
        let access = decode(at / 8, pair);
        if access.read & (a | b | c) != 0 {
            return Ok(None);
        }
        self.pending[write_slot] = access.write;
        self.m_bit = hi & (1 << 29) != 0;
        let branch = self.branch.take();
        self.pc = self.pc.wrapping_add(1);
        // The lower NOP is MOVE with an empty mask. When the upper
        // half is a NOP there is no competing VF read or flag write.
        let lower = hi >> 31 == 0 && (!FAST || lo != 0x8000033c);
        let upper = !FAST || hi & 0x7ff != 0x2ff;
        let dst = access.lower as usize;

        // In a paired issue the upper half still sees the previous VF.
        // Defer only the VF result. Pointer bumps and flags are immediate.
        let mut result = if !FAST || dst != 0 {
            self.vf[dst]
        } else {
            ZERO
        };
        let kick = if lower {
            self.lower::<FAST>(lo, visible, &mut result)?
        } else {
            None
        };
        if upper {
            if !FAST && lower {
                core::mem::swap(&mut result, &mut self.vf[dst]);
            }
            let lower_flags = self.flags();
            self.upper::<FAST>(hi)?;
            if lower {
                match lo >> 25 {
                    0x11 => self.clip = lower_flags.clip,
                    0x15 => self.status = lower_flags.status,
                    _ => (),
                }
            }
        }
        if lower && !access.discard && dst != 0 {
            self.vf[dst] = result;
        }
        if hi >> 31 != 0 {
            self.i = lo
        }
        self.vi[0] = 0;
        if !FAST {
            self.vf[0] = ZERO;
        }
        if let Some(pc) = branch {
            self.pc = pc
        }
        self.pc %= (C / 8) as u16;
        self.running = !self.end;
        self.end = hi & (1 << 30) != 0;
        Ok(kick)
    }
}

// The PC already points at the delay slot when the lower op executes.
fn branch_target(w: u32, pc: u16, a: u16, b: u16) -> Option<u16> {
    let take = match w >> 25 {
        0x24 | 0x25 => return Some(a),
        0x28 => a == b,
        0x29 => a != b,
        0x2c => (a as i16) < 0,
        0x2d => (a as i16) > 0,
        0x2e => (a as i16) <= 0,
        0x2f => (a as i16) >= 0,
        _ => true,
    };
    let offset = ((w << 21) as i32 >> 21) as u16;
    take.then_some(pc.wrapping_add(offset))
}

fn fields(reg: u32, mask: u32) -> u128 {
    (mask as u128) << (reg * 4)
}

// Both halves issue together. ACC and the special registers do not
// interlock. Broadcasts read one component regardless of the write mask.
fn vector_accesses(hi: u32, lo: u32) -> (u128, (u32, u32), (u32, u32)) {
    let lanes = hi >> 21 & 15;
    let s = hi >> 11 & 31;
    let t = hi >> 16 & 31;
    let op = hi & 63;
    let mut dst = hi >> 6 & 31;
    let f = if op >= 60 {
        dst = 0;
        special(hi)
    } else {
        op
    };
    let mut read = match f {
        0x2f if op >= 60 => 0,
        0x1f if op >= 60 => fields(s, 14) | fields(t, 1),
        0x10..=0x17 | 0x1d if op >= 60 => {
            dst = t;
            fields(s, lanes)
        }
        0..=0x1b => fields(s, lanes) | fields(t, 8 >> (f & 3)),
        0x1c..=0x27 => fields(s, lanes),
        0x2e => fields(s, 14) | fields(t, 14),
        _ => fields(s, lanes) | fields(t, lanes),
    };
    let mut target = 0;
    let mask = lo >> 21 & 15;
    if hi >> 31 == 0 {
        let s = lo >> 11 & 31;
        let t = lo >> 16 & 31;
        let fs = 8 >> (lo >> 21 & 3);
        let ft = 8 >> (lo >> 23 & 3);
        match lo >> 25 {
            0 => target = t,
            1 => read |= fields(s, mask),
            0x40 if lo & 63 >= 60 => match special(lo) {
                0x30 | 0x31 => {
                    target = t;
                    let mask = if special(lo) == 0x31 {
                        (mask >> 1) | ((mask & 1) << 3)
                    } else {
                        mask
                    };
                    read |= fields(s, mask);
                }
                0x34 | 0x36 | 0x3d | 0x40 | 0x41 | 0x64 => target = t,
                0x35 | 0x37 => read |= fields(s, mask),
                0x38 | 0x3a => read |= fields(s, fs) | fields(t, ft),
                0x39 => read |= fields(t, ft),
                0x3c | 0x42 | 0x43 | 0x78..=0x7a => read |= fields(s, fs),
                0x70..=0x73 => read |= fields(s, 14),
                0x76 => read |= fields(s, 15),
                _ => (),
            },
            _ => (),
        }
    }
    (read, (dst, lanes), (target, mask))
}
// Arithmetic and integer macros never launch a microprogram or access
// VU data memory. Keep the lower special group on the scalar path.
pub(crate) fn local_macro(w: u32) -> bool {
    match w & 63 {
        0..=0x32 | 0x34 | 0x35 => true,
        60..=63 => special(w) < 0x30,
        _ => false,
    }
}

fn special(w: u32) -> u32 {
    (w >> 4 & 0x7c) | (w & 3)
}

#[test]
fn local_lower_ops_cover_every_changed_branch_operand() {
    let mut vu = Vu1::default();
    // Distinct Is, It and Id expose pointer increments, link writes
    // and ALU destinations. Include every lower extended opcode.
    let args = 15 << 21 | 5 << 16 | 2 << 11;
    let normal = (0..128).map(|op| op << 25 | 3 << 6);
    let alu = (0..60).map(|op| 0x80000000 | 3 << 6 | op);
    let ext = (0..128).map(|sub| 0x8000003c | (sub & !3) << 4 | sub & 3);
    for op in normal.chain(alu).chain(ext) {
        let w = args | op;
        let Some(mask) = local_vi_write(w) else {
            continue;
        };
        vu.vi = core::array::from_fn(|i| i as u16 * 101);
        let before = vu.vi;
        assert_eq!(
            vu.lower::<false>(w, Flags::default(), &mut [0; 4]),
            Ok(None),
            "{w:x}"
        );
        for (i, old) in before.into_iter().enumerate().skip(1) {
            if old != vu.vi[i] {
                assert_eq!(mask, 1 << i, "missing VI{i} for {w:x}");
            }
        }
    }
}

// Widen the normal lanes before the multiply. Treat exponent 255 as
// finite and flush exponent zero with its original sign, independently
// of the host FP control register.
#[inline(always)]
fn widen(bits: [u32; 4]) -> [f64; 4] {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::*;
        // SAFETY: the two loads/stores span exactly four source/result lanes.
        unsafe {
            let raw = vld1q_u32(bits.as_ptr());
            let exp = vandq_u32(raw, vdupq_n_u32(0x7f800000));
            if vmaxvq_u32(exp) != 0x7f800000 {
                let normalized =
                    vbicq_u32(raw, vandq_u32(vceqzq_u32(exp), vdupq_n_u32(0x007fffff)));
                let lanes = vreinterpretq_f32_u32(normalized);
                let mut result = [0.0; 4];
                vst1q_f64(result.as_mut_ptr(), vcvt_f64_f32(vget_low_f32(lanes)));
                vst1q_f64(result.as_mut_ptr().add(2), vcvt_high_f64_f32(lanes));
                return result;
            }
        }
    }
    bits.map(unpack)
}

#[test]
fn widening_preserves_every_exponent_and_sign() {
    for e in 0..256 {
        let raw = e << 23;
        let bits = [raw, raw | 0x80123456, raw | 0x7fffff, 0x80000001];
        assert_eq!(
            widen(bits).map(f64::to_bits),
            bits.map(unpack).map(f64::to_bits)
        );
    }
}

// Structure the four lanes as independent operations so the host can
// vectorize them. Widen the PS2 significands exactly, preserving signed
// zero and exponent 255. Keep the product and accumulate separate.
#[inline]
fn arithmetic(
    f: u32,
    s: [u32; 4],
    t: [u32; 4],
    q: u32,
    i: u32,
    acc: [u32; 4],
    write_acc: bool,
) -> Option<([u32; 4], u16)> {
    let y = match f {
        0..=0x1b => [unpack(t[(f & 3) as usize]); 4],
        0x1c | 0x20 | 0x21 | 0x24 | 0x25 => [unpack(q); 4],
        0x1e | 0x22 | 0x23 | 0x26 | 0x27 => [unpack(i); 4],
        _ => widen(t),
    };
    let x = widen(s);
    let values: [f64; 4] = match f {
        0..=3 | 0x20 | 0x22 | 0x28 => core::array::from_fn(|l| x[l] + y[l]),
        4..=7 | 0x24 | 0x26 | 0x2c => core::array::from_fn(|l| x[l] - y[l]),
        8..=11 | 0x21 | 0x23 | 0x29 => {
            let a = widen(acc);
            core::array::from_fn(|l| a[l] + x[l] * y[l])
        }
        12..=15 | 0x25 | 0x27 | 0x2d => {
            let a = widen(acc);
            core::array::from_fn(|l| a[l] - x[l] * y[l])
        }
        0x18..=0x1c | 0x1e | 0x2a => core::array::from_fn(|l| x[l] * y[l]),
        0x2e => core::array::from_fn(|l| {
            let product = x[(l + 1) % 3] * y[(l + 2) % 3];
            if write_acc {
                product
            } else {
                unpack(acc[l]) - product
            }
        }),
        _ => return None,
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        Some(pack_vector(values))
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        Some(pack_scalar(values))
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn pack_vector(values: [f64; 4]) -> ([u32; 4], u16) {
    use core::arch::aarch64::*;
    // SAFETY: each load reads two f64s and the store writes four u32s.
    // Exponent comparisons use all 64 bits. In particular a product just
    // above the maximum can set overflow without changing its packed bits.
    unsafe {
        let a = vreinterpretq_u64_f64(vld1q_f64(values.as_ptr()));
        let b = vreinterpretq_u64_f64(vld1q_f64(values.as_ptr().add(2)));
        let top = vuzp2q_u32(vreinterpretq_u32_u64(a), vreinterpretq_u32_u64(b));
        let sign = vandq_u32(top, vdupq_n_u32(1 << 31));
        let zero = vcltq_u32(vbicq_u32(top, sign), vdupq_n_u32(897 << 20));
        let mag = |v| vandq_u64(v, vdupq_n_u64(u64::MAX >> 1));
        let overflow = |v| vcgtq_u64(mag(v), vdupq_n_u64(unpack(0x7fffffff).to_bits()));
        let exact_zero = |v| vceqzq_u64(mag(v));
        let over = vmovn_high_u64(vmovn_u64(overflow(a)), overflow(b));
        let under = vbicq_u32(
            zero,
            vmovn_high_u64(vmovn_u64(exact_zero(a)), exact_zero(b)),
        );
        let shifted = vshrn_high_n_u64::<29>(vshrn_n_u64::<29>(a), b);
        let raw = vsubq_u32(shifted, vdupq_n_u32(896 << 23));
        let clipped = vbslq_u32(over, vdupq_n_u32(0x7fffffff), raw);
        let mut packed = [0u32; 4];
        vst1q_u32(
            packed.as_mut_ptr(),
            vorrq_u32(sign, vbicq_u32(clipped, zero)),
        );
        let lanes = vld1q_u32([8, 4, 2, 1].as_ptr());
        let flags = |v, mask| vandq_u32(v, mask);
        let negative = vreinterpretq_u32_s32(vshrq_n_s32::<31>(vreinterpretq_s32_u32(sign)));
        let zs = vorrq_u32(flags(zero, lanes), flags(negative, vshlq_n_u32::<4>(lanes)));
        let uo = vorrq_u32(
            flags(under, vshlq_n_u32::<8>(lanes)),
            flags(over, vshlq_n_u32::<12>(lanes)),
        );
        (packed, vaddvq_u32(vorrq_u32(zs, uo)) as u16)
    }
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
fn pack_scalar(values: [f64; 4]) -> ([u32; 4], u16) {
    let packed = values.map(pack);
    let flags: [u16; 4] = core::array::from_fn(|l| {
        let v = values[l];
        let bits = packed[l];
        let zero = bits << 1 == 0;
        u16::from(zero)
            | ((bits >> 31) as u16) << 4
            | u16::from(v != 0. && zero) << 8
            | u16::from(v.abs() > unpack(0x7fffffff)) << 12
    });
    (
        packed,
        flags[0] << 3 | flags[1] << 2 | flags[2] << 1 | flags[3],
    )
}

#[test]
fn min_max_preserve_the_selected_bits_and_flags() {
    let mut vu = Vu0::default();
    vu.vf[1] = [0x80000000, 0x512a, 0x7f804567, 0xbf800000];
    vu.vf[2] = [0x00000000, 0x4567, 0x7f800000, 0x80000001];
    vu.vf[3] = [1, 2, 3, 4];
    vu.mac = 0x5555;
    vu.status = 0xaaa;
    let xyzw = 15 << 21 | 2 << 16 | 1 << 11 | 3 << 6;
    let yz = 6 << 21 | 1 << 16 | 1 << 11 | 3 << 6;
    for op in [0x2b, 0x2f] {
        vu.upper::<true>(yz | op).unwrap();
        assert_eq!(vu.vf[3], [1, 0x512a, 0x7f804567, 4]);
    }
    vu.upper::<false>(xyzw | 0x2b).unwrap();
    assert_eq!(vu.vf[3], [0, 0x4567, 0x7f804567, 0x80000001]);
    vu.upper::<true>(xyzw | 0x15).unwrap(); // MINIy
    assert_eq!(vu.vf[3], [0x4567, 0x4567, 0x4567, 0xbf800000]);
    vu.i = 0x80000000;
    vu.upper::<true>(xyzw | 0x1d).unwrap(); // MAXi
    assert_eq!(vu.vf[3], [vu.i, vu.i, 0x7f804567, vu.i]);
    assert_eq!((vu.mac, vu.status), (0x5555, 0xaaa));
}

#[test]
fn wide_arithmetic_matches_scalar_registers_and_flags() {
    let mut slow = Vu0::default();
    let mut fast = Vu0::default();
    let mut seed = 19u32;
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    for k in 0..96 {
        let s = match k {
            0 => [0, 0x80000000, 0x7fffff, 0x807fffff],
            1 => [0x7fffffff, 0xffffffff, 0x00800000, 0x80800000],
            2 => [1f32.to_bits(), 0xbf800000, 0x7fc00000, 0x3f7fffff],
            _ => core::array::from_fn(|_| random()),
        };
        let t = if k < 3 {
            s
        } else {
            core::array::from_fn(|_| random())
        };
        let acc = core::array::from_fn(|_| random());
        for f in 0..48 {
            for dst in [0, 1, 3, 32] {
                let op = if dst == 32 {
                    60 | (f & 3) | ((f & !3) << 4)
                } else {
                    f | (dst << 6)
                };
                for mask in 0..16 {
                    let w = mask << 21 | 2 << 16 | 1 << 11 | op;
                    for vu in [&mut slow, &mut fast] {
                        vu.vf[1] = s;
                        vu.vf[2] = t;
                        vu.vf[3] = acc;
                        vu.acc = acc;
                        vu.q = t[1];
                        vu.i = s[0];
                        vu.mac = 0xaaaa;
                        vu.status = 0x2aa;
                    }
                    assert_eq!(slow.upper::<false>(w), fast.upper::<true>(w));
                    assert_eq!(slow.vf, fast.vf, "VF {w:x}");
                    assert_eq!(slow.acc, fast.acc, "ACC {w:x}");
                    assert_eq!(
                        (slow.mac, slow.status, slow.clip),
                        (fast.mac, fast.status, fast.clip),
                        "flags {w:x}"
                    );
                }
            }
        }
    }
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon"))]
#[test]
fn vector_pack_matches_sign_zero_underflow_and_overflow_boundaries() {
    for e in 0u64..=2046 {
        for frac in [
            0,
            1,
            (1 << 52) - 1,
            0x7fffffu64 << 29,
            (0x7fffffu64 << 29) + 1,
        ] {
            let x = f64::from_bits((e << 52) | frac);
            let input = [x, -x, -0., 0.];
            assert_eq!(pack_vector(input), pack_scalar(input));
        }
    }
}
