//! Vector arithmetic shared by COP2 macro mode and microprogram execution.
//! Micro addresses count instruction pairs, data addresses count quadwords.
use crate::float::{pack, sqrt, unpack};
use core::sync::atomic::{AtomicU32, Ordering};
use emu_common::state::{InvalidState, Result as StateResult, State, Stream};
use issue::{PairCache, sets_mac, upper_op};

mod efu;
mod issue;
mod lanes;
mod preview;
pub use preview::Preview;
#[cfg(test)]
pub(crate) mod tests;

pub type Vu0 = VuCore<4096, 4096>;
pub type Vu1 = VuCore<16384, 16384>;
pub type Vu0Cache = issue::PairCache<4096, 4096, 512>;
pub type Vu1Cache = issue::PairCache<16384, 16384, 2048>;

/// What vector operations report. STATUS gathers the lanes of each nibble of
/// MAC and keeps a sticky copy, but only few programs read it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    /// MAC, and above it all of them since FSSET.
    since: u32,
    /// The bits of STATUS in which it differs from what these give.
    odd: u16,
    pub clip: u32,
}
impl Flags {
    pub fn new(mac: u16, status: u16, clip: u32) -> Self {
        let mut flags = Self {
            since: mac.into(),
            odd: 0,
            clip,
        };
        flags.set_status(status);
        flags
    }
    pub fn mac(self) -> u16 {
        self.since as u16
    }
    pub fn status(self) -> u16 {
        status(self.since) ^ self.odd
    }
    fn set_status(&mut self, to: u16) {
        self.since = self.since & 0xffff | sticky(to);
        self.odd = status(self.since) ^ to;
    }
    fn set_mac(&mut self, mac: u16) {
        self.since = since(self.since, mac);
        self.odd &= !15;
    }
}
impl PartialEq for Flags {
    fn eq(&self, other: &Self) -> bool {
        let all = |v: &Self| (v.mac(), v.status(), v.clip);
        all(self) == all(other)
    }
}
impl State for Flags {
    fn state(&mut self, s: &mut Stream<'_>) -> StateResult {
        let (mut mac, mut status) = (self.mac(), self.status());
        mac.state(s)?;
        status.state(s)?;
        self.clip.state(s)?;
        *self = Self::new(mac, status, self.clip);
        Ok(())
    }
}
/// The next MAC, in front of those before it.
#[inline(always)]
fn since(before: u32, mac: u16) -> u32 {
    before & 0xffff_0000 | u32::from(mac) << 16 | u32::from(mac)
}
/// The STATUS that they give.
#[inline(always)]
fn status(since: u32) -> u16 {
    let any = |mac: u32| {
        let pairs = mac | mac >> 1;
        (((pairs | pairs >> 2) & 0x1111) * 0x1248) >> 12 & 15
    };
    (any(since) | any(since >> 16) << 6) as u16
}
/// Its sticky flags as if from one lane.
#[inline(always)]
fn sticky(status: u16) -> u32 {
    let bits = u32::from(status >> 6 & 15);
    let bits = (bits | bits << 6) & 0x303;
    ((bits | bits << 3) & 0x1111) << 16
}

/// What a microprogram changes, besides its data memory.
macro_rules! registers {
    ($($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq)]
        struct Registers {
            $($field: $ty),+
        }
        impl<const C: usize, const D: usize> VuCore<C, D> {
            fn registers(&self) -> Registers {
                Registers { $($field: self.$field),+ }
            }
            fn restore(&mut self, saved: Registers) {
                $(self.$field = saved.$field;)+
            }
        }
    };
}
registers!(
    vf: [[u32; 4]; 32],
    vi: [u16; 16],
    acc: [u32; 4],
    q: u32,
    i: u32,
    p: u32,
    r: u32,
    flags: Flags,
    running: bool,
    break_enable: u8,
    stopped: u8,
    pc: u16,
    branch: Option<u16>,
    end: bool,
    division: Option<(u8, u32)>,
    head: usize,
    flag_pipe: [Flags; 3],
    m_bit: bool,
    pending: [u128; 3],
);

/// The way back from a run ahead of the board.
#[derive(Default)]
struct Undo {
    saved: Option<Registers>,
    // Quadwords loaded and stored since the mark, one bit each.
    used: [[u64; 16]; 2],
}

pub struct VuCore<const C: usize, const D: usize> {
    code: [u8; C],
    pub data: [u8; D],
    pub vf: [[u32; 4]; 32],
    pub vi: [u16; 16],
    pub acc: [u32; 4],
    pub q: u32,
    pub i: u32,
    pub p: u32,
    pub r: u32,
    pub flags: Flags,
    pub running: bool,
    // FBRST.DE/TE in bits 2..3 of this unit's byte. A branch can
    // already have a stop reason while its delay pair is still due.
    break_enable: u8,
    stopped: u8,
    pub pc: u16,
    cmsar: u16,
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
    // Host-only. The epoch names one state of the micro memory of one core.
    epoch: u64,
    // Only shadow cores hold a revision borrowed from a different core.
    source: Option<u64>,
    // Host-only. Operations already reported on the board, or encountered
    // in the current prediction on a private copy.
    efu_seen: u16,
    undo: Undo,
    // What the first store since the mark replaced, for each quadword.
    old: [u8; D],
    spare: [u8; 16],
    late: [u32; 4],
    // Flags that the current line can look back at.
    seen: [[u32; 64]; 2],
}
impl<const C: usize, const D: usize> State for VuCore<C, D> {
    fn state(&mut self, s: &mut Stream<'_>) -> StateResult {
        s.bytes(self.code_mut())?;
        s.bytes(&mut self.data)?;
        self.vf.state(s)?;
        self.vi.state(s)?;
        self.acc.state(s)?;
        self.q.state(s)?;
        self.i.state(s)?;
        self.p.state(s)?;
        self.r.state(s)?;
        self.flags.state(s)?;
        // Extend the old 0/1 run byte. With debugging disabled a
        // normal idle or running unit still has the old encoding.
        let mut run = u8::from(self.running) | self.stopped | self.break_enable << 2;
        run.state(s)?;
        self.running = run & 1 != 0;
        self.stopped = run & 14;
        self.break_enable = (run >> 2) & 12;
        if run >= 64 || !matches!(self.stopped, 0 | 2 | 4 | 8) {
            return Err(InvalidState);
        }
        self.pc.state(s)?;
        self.cmsar.state(s)?;
        self.top.state(s)?;
        self.itop.state(s)?;
        self.branch.state(s)?;
        self.end.state(s)?;
        if self.running && self.stopped != 0 && (!self.end || self.stopped == 8) {
            return Err(InvalidState);
        }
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
        static CORES: AtomicU32 = AtomicU32::new(1);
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
            flags: Flags::default(),
            running: false,
            break_enable: 0,
            stopped: 0,
            pc: 0,
            cmsar: 0,
            top: 0,
            itop: 0,
            branch: None,
            end: false,
            division: None,
            head: 0,
            flag_pipe: [Flags::default(); 3],
            m_bit: false,
            pending: [0; 3],
            epoch: u64::from(CORES.fetch_add(1, Ordering::Relaxed)) << 40,
            source: None,
            efu_seen: 0,
            undo: Undo::default(),
            old: [0; D],
            spare: [0; 16],
            late: [0; 4],
            seen: [[0; 64]; 2],
        }
    }
}

impl<const C: usize, const D: usize> VuCore<C, D> {
    /// The micro memory.
    pub fn code(&self) -> &[u8; C] {
        &self.code
    }
    /// The micro memory for writing. Decoded lines are compared again.
    pub fn code_mut(&mut self) -> &mut [u8; C] {
        self.source = None;
        self.epoch += 1;
        &mut self.code
    }
    pub fn entry(&self) -> u16 {
        self.cmsar
    }
    pub fn start_at_entry(&mut self, entry: u16) {
        self.cmsar = entry;
        self.start(entry & ((C / 8) - 1) as u16);
    }
    pub fn start(&mut self, pc: u16) {
        // A stopped microprogram has drained the flag pipeline.
        self.head = 0;
        self.flag_pipe = [self.flags; 3];
        self.pending = [0; 3];
        self.m_bit = false;
        self.pc = pc;
        self.running = true;
        self.stopped = 0;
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
    /// From the VIF, both Run and Stop block a new microprogram.
    pub fn blocks_vif(&self) -> bool {
        self.running || self.stopped != 0
    }

    /// D and T stops request an interrupt. Force Break does not.
    pub fn debug_halted(&self) -> bool {
        !self.running && matches!(self.stopped, 2 | 4)
    }

    // VU User's Manual sections 1.3 and 7.3.1. RS and FB are strobes.
    // RS wins when both are written, including an all-ones CTC2.
    fn write_fbrst(&mut self, value: u32) {
        self.break_enable = value as u8 & 12;
        let reset = value & 2 != 0;
        if reset {
            self.flags = Flags::default();
            self.break_enable = 0;
            self.stopped = 0;
        } else if value & 1 != 0 {
            if !self.running && self.stopped != 0 {
                return;
            }
            self.stopped = 8;
        } else {
            return;
        }
        self.running = false;
        self.branch = None;
        self.end = false;
        self.division = None;
        self.m_bit = false;
    }

    pub fn control(&self, r: usize) -> u32 {
        match r {
            0..=15 => self.vi[r] as u32,
            16 => self.flags.status().into(),
            17 => self.flags.mac().into(),
            18 => self.flags.clip,
            20 => self.r,
            21 => self.i,
            22 => self.q,
            26 => self.pc as u32,
            27 => self.cmsar as u32,
            28 => self.break_enable.into(),
            29 if self.running => 1,
            29 => self.stopped.into(),
            // Reserved. CMSAR1 is routed by the EE bus.
            19 | 23..=25 | 30 => {
                emu_common::probe::gap("EE-COP2-read", r as u32);
                0
            }
            _ => 0,
        }
    }
    pub fn set_control(&mut self, r: usize, v: u32) {
        match r {
            1..=15 => self.vi[r] = v as u16,
            16 => self.flags.set_status(v as u16),
            18 => self.flags.clip = v & 0xffffff,
            20 => self.r = v & 0x7fffff | ZERO[3],
            21 => self.i = v,
            22 => self.q = v,
            // CTC2 to CMSAR0 only selects the entry point. VCALLMSR
            // launches it independently of the stopped micro PC (TPC).
            27 => self.cmsar = v as u16,
            28 => self.write_fbrst(v),
            19 | 23..=25 | 30 => emu_common::probe::gap("EE-COP2-write", r as u32),
            _ => (),
        }
    }
    /// A VCALLMS occupies the execution unit. Interlocked writes can
    /// proceed early when a microinstruction grants access with M.
    pub fn interlocked(&self, word: u32) -> bool {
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
            0x39 => self.start(self.cmsar),
            0x30..=0x35 => {
                self.lower(w & 0x1ffffff | 0x80000000, self.flags)?;
            }
            60..=63 if special(w) >= 0x30 => {
                self.lower(w & 0x1ffffff | 0x80000000, self.flags)?;
                if let Some((_, q)) = self.division.take() {
                    self.q = q
                }
            }
            _ => match upper_op(w) {
                Some((run, args)) => {
                    self.flags.since = run(self, args, &[], self.flags.since);
                    if sets_mac(w) {
                        self.flags.odd &= !15;
                    }
                }
                None => self.upper(w)?,
            },
        }
        self.vi[0] = 0;
        self.vf[0] = ZERO;
        Ok(())
    }
    /// As `macro_op`, where `op` is the function, or 64 and the second
    /// function. False if it is reserved. With a constant `op`, only that
    /// operation remains.
    #[inline(always)]
    pub(crate) fn macro_known(&mut self, w: u32, op: u32) -> bool {
        if matches!(op, 0x30..=0x35 | 0x70..) {
            return self.macro_op(w).is_ok();
        }
        let w = match op.checked_sub(64) {
            None => w & !63 | op,
            Some(f) => w & !0x7ff | (f & 0x7c) << 4 | 0x3c | f & 3,
        };
        let Some((run, args)) = upper_op(w) else {
            return false;
        };
        self.flags.since = run(self, args, &[], self.flags.since);
        if sets_mac(w) {
            self.flags.odd &= !15;
        }
        self.vi[0] = 0;
        self.vf[0] = ZERO;
        true
    }
    fn upper(&mut self, w: u32) -> Result<(), u8> {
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
                    self.flags.clip = (self.flags.clip << 6 | flags) & 0xffffff;
                    return Ok(());
                }
                0x10..=0x17 | 0x1d => d = t,
                _ => {
                    acc = true;
                    f = sub
                }
            }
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
                    0..=3 | 0x20 | 0x22 | 0x28 => lanes::add(a, y),
                    4..=7 | 0x24 | 0x26 | 0x2c => lanes::add(a, -y),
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
        self.flags.set_mac(mac);
        Ok(())
    }
    /// Let the next runs be taken back.
    pub fn mark(&mut self) {
        self.undo.used = Default::default();
        self.undo.saved = Some(self.registers());
    }
    /// Up to `len` quadwords from one on, as far as they lie in one piece.
    /// With `old`, stop before one that the marked run stored to.
    pub fn quads(&self, n: u16, len: usize, old: bool) -> &[[u8; 16]] {
        let quads = self.data.as_chunks().0;
        let start = usize::from(n) % quads.len();
        let mut end = quads.len().min(start + len);
        if old {
            let mut at = start;
            while at < end {
                let stores = self.undo.used[1][at / 64] >> (at % 64);
                if stores != 0 {
                    end = end.min(at + stores.trailing_zeros() as usize);
                    break;
                }
                at = (at / 64 + 1) * 64;
            }
        }
        &quads[start..end]
    }
    /// Original contents of a quadword overwritten since the current mark.
    pub fn overwritten_quad(&self, n: u16) -> Option<&[u8; 16]> {
        self.undo.saved.as_ref()?;
        let at = usize::from(n) % (D / 16);
        (self.undo.used[1][at / 64] >> (at % 64) & 1 != 0)
            .then(|| &self.old.as_chunks::<16>().0[at])
    }
    /// Whether the marked run loaded or stored any of `len` quadwords. The
    /// interval can wrap around the end of the memory.
    pub fn touched(&self, start: usize, len: usize) -> bool {
        let size = D / 16;
        let mut at = start % size;
        let mut left = len.min(size);
        let [loads, stores] = &self.undo.used;
        while left != 0 {
            let bit = at % 64;
            let n = left.min(64 - bit).min(size - at);
            if (loads[at / 64] | stores[at / 64]) >> bit & (u64::MAX >> (64 - n)) != 0 {
                return true;
            }
            at = (at + n) % size;
            left -= n;
        }
        false
    }
    /// Return to the last mark and repeat only the first `cycles`.
    pub fn rewind<const N: usize>(&mut self, cache: &mut PairCache<C, D, N>, cycles: u32) {
        let Some(saved) = self.undo.saved.take() else {
            return;
        };
        let data = self.data.as_chunks_mut::<16>().0;
        let old = self.old.as_chunks::<16>().0;
        for (n, mut stores) in self.undo.used[1].into_iter().enumerate() {
            while stores != 0 {
                let at = 64 * n + stores.trailing_zeros() as usize;
                data[at] = old[at];
                stores &= stores - 1;
            }
        }
        self.restore(saved);
        if cycles != 0 {
            let run = self.run_cached(cache, cycles);
            debug_assert_eq!(run, (cycles, Ok(None)));
        }
    }
    /// The last run has become definite.
    pub fn unmark(&mut self) {
        self.undo.saved = None;
    }
    /// Note an access to the quadword `at` before it happens. The first
    /// store since the mark keeps the old value. Which one that is cannot
    /// be predicted, so the others copy it too, to a place nobody reads.
    #[inline(always)]
    fn log<const STORE: bool>(&mut self, at: usize) {
        let used = &mut self.undo.used[usize::from(STORE)][at / 64];
        let bit = 1 << (at % 64);
        let first = *used & bit == 0;
        *used |= bit;
        if STORE {
            let to = if first {
                &mut self.old.as_chunks_mut::<16>().0[at]
            } else {
                &mut self.spare
            };
            *to = self.data.as_chunks::<16>().0[at];
        }
    }
    pub fn quad(&self, n: u16) -> u128 {
        let addr = n as usize * 16 % D;
        u128::from_le_bytes(self.data[addr..addr + 16].try_into().unwrap())
    }
    fn note_efu(&mut self, ops: u16) {
        let mut first = ops & !self.efu_seen;
        self.efu_seen |= ops;
        if self.source.is_none() {
            while first != 0 {
                emu_common::probe::gap("VU-EFU-approximate", 0x70 + first.trailing_zeros());
                first &= first - 1;
            }
        }
    }
    fn lower(&mut self, w: u32, visible: Flags) -> Result<Option<u16>, u8> {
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
            let quad = addr as usize % (D / 16);
            if store {
                self.log::<true>(quad);
            } else {
                self.log::<false>(quad);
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
                    self.vf[reg][l] = u32::from_le_bytes(word.try_into().unwrap())
                }
            }
        } else if matches!(op, 4 | 5) || ext && matches!(sub, 0x3e | 0x3f) {
            let at = a.wrapping_add(if ext { 0 } else { imm }) as usize * 16 % D;
            let store = op == 5 || ext && sub == 0x3f;
            if store {
                self.log::<true>(at / 16);
            } else {
                self.log::<false>(at / 16);
            }
            for l in 0..4 {
                if lanes & (8 >> l) == 0 {
                    continue;
                }
                let i = at + 4 * l;
                if store {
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
                            self.vf[t][l] = match sub {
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
                0x70..=0x76 | 0x78..=0x7a | 0x7c..=0x7e => {
                    self.note_efu(1 << (sub & 15));
                    self.p = efu::evaluate(sub, self.vf[s], fs);
                }
                // WAITP. Results are still made available immediately.
                0x7b => (),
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
                0x11 => self.flags.clip = w & 0xffffff,
                0x12 => self.vi[1] = u16::from(visible.clip & w & 0xffffff != 0),
                0x13 => self.vi[1] = u16::from((visible.clip | w) & 0xffffff == 0xffffff),
                0x14..=0x17 => {
                    // VU User's Manual pp. 152–155. Imm12 is split across
                    // bit 21 and bits 10..0. FSSET updates only DS..ZS.
                    let mask = ((w >> 10 & 0x800) | (w & 0x7ff)) as u16;
                    let flags = visible.status() & 0xfff;
                    match op {
                        0x14 => self.vi[t & 15] = u16::from(flags == mask),
                        0x15 => {
                            let kept = self.flags.status() & 63;
                            self.flags.set_status(kept | mask & 0xfc0);
                        }
                        0x16 => self.vi[t & 15] = flags & mask,
                        _ => self.vi[t & 15] = flags | mask,
                    }
                }
                0x18 => self.vi[t & 15] = u16::from(a == visible.mac()),
                0x1a => self.vi[t & 15] = a & visible.mac(),
                0x1b => self.vi[t & 15] = a | visible.mac(),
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
        let event = self.step_pair();
        // Constant even if a reserved encoding interrupts the pair.
        self.vi[0] = 0;
        self.vf[0] = ZERO;
        event
    }

    /// As `run_cached`, but stop in front of an XGKICK.
    pub fn run_to_kick<const N: usize>(
        &mut self,
        cache: &mut PairCache<C, D, N>,
        limit: u32,
    ) -> (u32, Result<(), u8>) {
        let (used, event) = self.run::<N, true>(cache, limit);
        (used, event.map(|_| ()))
    }

    /// Issue one cycle with predecoded operands. Pipeline contents,
    /// branch targets and flags are always read live.
    pub fn step_cached<const N: usize>(
        &mut self,
        cache: &mut PairCache<C, D, N>,
    ) -> Result<Option<u16>, u8> {
        self.run_cached(cache, 1).1
    }

    /// Issue until the cycle limit, an XGKICK, an exception, or
    /// microprogram end. A stalled pipeline still consumes one cycle.
    pub fn run_cached<const N: usize>(
        &mut self,
        cache: &mut PairCache<C, D, N>,
        limit: u32,
    ) -> (u32, Result<Option<u16>, u8>) {
        self.run::<N, false>(cache, limit)
    }

    // Rotating the arrays would take six calls to the C library.
    #[inline(always)]
    fn canonicalize(&mut self) {
        let [a, b, c] = self.flag_pipe;
        let [d, e, f] = self.pending;
        (self.flag_pipe, self.pending) = match core::mem::take(&mut self.head) {
            0 => return,
            1 => ([b, c, a], [e, f, d]),
            _ => ([c, a, b], [f, d, e]),
        };
    }

    /// The reference for one cycle, with the newest pipeline stage last.
    fn step_pair(&mut self) -> Result<Option<u16>, u8> {
        if !self.running {
            return Ok(None);
        }
        // Advance on WAITQ stalls too. At issue the newest result is
        // from cycle N-1, so three more stages expose N-4 to the lower op.
        let visible = self.flag_pipe[0];
        let [a, b, c] = self.pending;
        self.flag_pipe = [self.flag_pipe[1], self.flag_pipe[2], self.flags];
        self.pending = [b, c, 0];
        let at = self.pc as usize * 8 % C;
        let lo = u32::from_le_bytes(self.code[at..at + 4].try_into().unwrap());
        let hi = u32::from_le_bytes(self.code[at + 4..at + 8].try_into().unwrap());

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
        let access = Access::decode(hi, lo);
        if access.read & (a | b | c) != 0 {
            return Ok(None);
        }
        self.pending[2] = access.write;
        self.m_bit = hi & (1 << 29) != 0;
        let branch = self.branch.take();
        self.pc = self.pc.wrapping_add(1);

        // In a paired issue the upper half still sees the previous VF.
        // Defer only the VF result. Pointer bumps and flags are immediate.
        let dst = access.target as usize;
        let mut result = self.vf[dst];
        let mut kick = None;
        if hi >> 31 == 0 {
            kick = self.lower(lo, visible)?;
            core::mem::swap(&mut result, &mut self.vf[dst]);
        }
        let lower_flags = self.flags;
        self.upper(hi)?;
        if hi >> 31 == 0 {
            match lo >> 25 {
                0x11 => self.flags.clip = lower_flags.clip,
                0x15 => self.flags.set_status(lower_flags.status()),
                _ => (),
            }
            if !access.discard {
                self.vf[dst] = result;
            }
        } else {
            self.i = lo
        }
        if let Some(pc) = branch {
            self.pc = pc
        }
        self.pc %= (C / 8) as u16;
        self.running = !self.end;
        self.end = hi & (1 << 30) != 0;
        if self.running && self.break_enable != 0 {
            let reason = if hi & (1 << 28) != 0 && self.break_enable & 4 != 0 {
                2 // D
            } else if hi & (1 << 27) != 0 && self.break_enable & 8 != 0 {
                4 // T
            } else {
                0
            };
            if reason != 0 {
                self.stopped = reason;
                // Only a branch gets a delay pair, taken or not. An
                // immediate with the same low word is not a branch.
                self.end = hi >> 31 == 0
                    && matches!(
                        lo >> 25,
                        0x20 | 0x21 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2c..=0x2f
                    );
                self.running = self.end;
            }
        }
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

/// Register lanes that one pair reads, and those it leaves pending.
struct Access {
    read: u128,
    write: u128,
    /// VF written by the lower half, or zero.
    target: u32,
    discard: bool,
}
impl Access {
    fn decode(hi: u32, lo: u32) -> Self {
        let (read, upper, lower) = vector_accesses(hi, lo);
        // A paired upper write wins for the whole register, including
        // disjoint masks. Other lower effects (e.g. address updates) remain.
        let discard = upper.0 != 0 && upper.0 == lower.0;
        let write = fields(upper.0, upper.1) | if discard { 0 } else { fields(lower.0, lower.1) };
        Self {
            read,
            write: write & !15,
            target: lower.0,
            discard,
        }
    }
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
                0x3c | 0x42 | 0x43 | 0x78..=0x7a | 0x7c..=0x7e => read |= fields(s, fs),
                0x74 => read |= fields(s, 12),
                0x75 => read |= fields(s, 10),
                0x70..=0x73 => read |= fields(s, 14),
                0x76 => read |= fields(s, 15),
                _ => (),
            },
            _ => (),
        }
    }
    (read, (dst, lanes), (target, mask))
}
/// VCALLMS and VCALLMSR start a microprogram, which the board must clock.
pub(crate) fn launches(w: u32) -> bool {
    matches!(w & 63, 0x38 | 0x39)
}

fn special(w: u32) -> u32 {
    (w >> 4 & 0x7c) | (w & 3)
}
