//! Predecoded instruction pairs, and lines of them. Each half that does
//! anything has a small function taking its operands in a register. Rare
//! encodings leave the whole pair to `step_pair`, which also defines what
//! the others do.
use super::{Access, VuCore, ZERO, lanes::*, since, special, status, sticky};
use crate::float::{pack, sqrt, unpack};
use alloc::{boxed::Box, vec, vec::Vec};

/// Operands of one half. A broadcast or a division numbers its sources
/// among the 128 lanes of the register file.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Args {
    s: u8,
    t: u8,
    /// The destination, or an entry of `VuCore::seen` for flag instructions.
    d: u8,
    mask: u8,
    /// An immediate. For an upper instruction, the entry for its flags.
    imm: u32,
}
/// It runs its half, and then the steps behind it. The last argument and the
/// result are the MAC flags, with all of those since FSSET above them.
pub(super) type Op<const C: usize, const D: usize> =
    fn(&mut VuCore<C, D>, Args, &[Step<C, D>], u32) -> u32;

/// Indices into `VuCore::seen`: MAC with STATUS above it, and CLIP.
const MAC: usize = 0;
const CLIP: usize = 1;
/// An entry that nothing reads.
const UNSEEN: u8 = 63;

const UPPER: u32 = 1;
const LOWER: u32 = 1 << 1;
/// The upper half reads what the lower one replaces.
const COMMIT: u32 = 1 << 2;
const IMMEDIATE: u32 = 1 << 3;
const END: u32 = 1 << 4;
const INTERLOCK: u32 = 1 << 5;
const DIVIDER: u32 = 1 << 6;
const SLOW: u32 = 1 << 7;
const KICK: u32 = 1 << 8;
const BRANCH: u32 = 1 << 9;
/// Reads Q.
const QUOTIENT: u32 = 1 << 10;
/// Writes to VF00 or VI00, which must keep their values.
const ZEROED: u32 = 1 << 11;
/// Flags that the lower half reads as they were four cycles ago, and those
/// that the pair replaces.
const READS_MAC: u32 = 1 << 12;
const READS_CLIP: u32 = 1 << 13;
const SETS_MAC: u32 = 1 << 14;
const SETS_CLIP: u32 = 1 << 15;
/// Reads or replaces STATUS, which only lines keep in their way.
const STATUS: u32 = 1 << 16;
/// An unmasked LQ with a live destination, or an unmasked SQ.
const FULL_TRANSFER: u32 = 1 << 17;

/// What a pair does once it issues.
#[derive(Clone, Copy)]
struct Pair<const C: usize, const D: usize> {
    upper: Op<C, D>,
    lower: Op<C, D>,
    up: Args,
    low: Args,
    kind: u32,
    /// VF written by the lower half.
    target: u8,
}

/// One call of a line. It ends with the next one, which optimized builds
/// turn into a jump.
#[derive(Clone, Copy)]
pub(super) struct Step<const C: usize, const D: usize> {
    run: Op<C, D>,
    args: Args,
}
#[inline(always)]
fn go<const C: usize, const D: usize>(v: &mut VuCore<C, D>, steps: &[Step<C, D>], mac: u32) -> u32 {
    match steps {
        [step, rest @ ..] => (step.run)(v, step.args, rest, mac),
        [] => mac,
    }
}
#[inline(always)]
fn then<const C: usize, const D: usize>(
    v: &mut VuCore<C, D>,
    r: Args,
    rest: &[Step<C, D>],
    mac: u32,
    f: impl FnOnce(&mut VuCore<C, D>, Args),
) -> u32 {
    f(v, r);
    go(v, rest, mac)
}
macro_rules! op {
    ($f:expr) => {
        |v, r, rest, mac| then(v, r, rest, mac, $f)
    };
}

/// Pairs that follow each other without a kick, an exception or the end of
/// the program. Only the first may use the divider. Its steps leave out the
/// pairs that do nothing.
#[derive(Clone, Copy)]
struct Line {
    /// Lanes read in the first cycle, the first two and the first three.
    early: [u128; 3],
    /// Lanes that each of the last three cycles leaves pending.
    writes: [u128; 3],
    /// The state of the micro memory that the line was compared with.
    epoch: u64,
    /// Its own number, and that of a line whose results it does not wait
    /// for.
    id: u32,
    after: u32,
    /// Cycles with the stalls inside, or the maximum if nothing can run.
    cycles: u32,
    first: u32,
    steps: u16,
    /// The pair to go on with, unless a branch replaces it.
    next: u16,
    pairs: u8,
    /// Entries of `VuCore::seen` that the next three cycles look back at.
    tail: [[u8; 3]; 2],
    /// When the first and the last readers of Q issue.
    quotient: [u8; 2],
    kind: u8,
    interlock: bool,
}
/// Needs flags from before the line, or leaves some of them to the next.
const LOOKS_BACK: u8 = 1;
/// Reads Q or starts with the divider.
const MEETS_DIVIDER: u8 = 2;
const DIVIDES: u8 = 4;
/// Takes one or two cycles, so that older results are still pending.
const SHORT: u8 = 8;
/// The last pair is a branch, and its delay slot is not in the line.
const OPEN: u8 = 16;
/// The number of no line.
const APART: u32 = u32::MAX;
/// The most pairs in a line, apart from a delay slot.
const LINE: usize = 16;
/// Steps that the cache can hold for each pair of the micro memory.
const STEPS: usize = 8;
impl Line {
    const UNKNOWN: Self = Self {
        early: [0; 3],
        writes: [0; 3],
        epoch: 0,
        id: 0,
        after: 0,
        cycles: u32::MAX,
        first: 0,
        steps: 0,
        next: 0,
        pairs: u8::MAX,
        tail: [[0; 3]; 2],
        quotient: [u8::MAX, 0],
        kind: 0,
        interlock: false,
    };
}

/// Direct-mapped microinstruction cache. It holds no guest state, and only
/// the accelerated step consults it. The two instruction words determine a
/// pair, and every use compares them. A line is compared again only after
/// the micro memory was open to changes.
pub struct PairCache<const C: usize, const D: usize, const N: usize> {
    code: [u64; N],
    pairs: [Pair<C, D>; N],
    /// VF lanes that each pair reads, and those it leaves pending.
    lanes: [[u128; 2]; N],
    lines: Box<[Line; N]>,
    steps: Vec<Step<C, D>>,
    /// The lines decoded so far.
    count: u32,
}
impl<const C: usize, const D: usize, const N: usize> Default for PairCache<C, D, N> {
    fn default() -> Self {
        assert!(N.is_power_of_two());
        let (pair, lanes) = Pair::decode(0);
        Self {
            code: [0; N],
            pairs: [pair; N],
            lanes: [lanes; N],
            lines: vec![Line::UNKNOWN; N].try_into().ok().unwrap(),
            steps: Vec::new(),
            count: 0,
        }
    }
}
impl<const C: usize, const D: usize, const N: usize> PairCache<C, D, N> {
    #[inline(always)]
    fn check(&mut self, index: usize, code: u64) {
        if self.code[index % N] != code {
            self.replace(index, code);
        }
    }
    #[cold]
    fn replace(&mut self, index: usize, code: u64) {
        self.code[index % N] = code;
        (self.pairs[index % N], self.lanes[index % N]) = Pair::decode(code);
        // Every line that this pair may belong to.
        for back in 0..=LINE.min(N - 1) {
            self.lines[index.wrapping_sub(back) % N] = Line::UNKNOWN;
        }
    }

    /// Bring the line at `index` up to date with the micro memory.
    #[cold]
    #[inline(never)]
    fn confirm(&mut self, index: usize, core: &VuCore<C, D>) {
        let code = core.code.as_chunks::<8>().0;
        let pairs = self.lines[index].pairs;
        let end = index + usize::from(pairs).max(1);
        let same = pairs != u8::MAX
            && self.code[index..end]
                .iter()
                .zip(&code[index..end])
                .all(|(a, b)| *a == u64::from_le_bytes(*b));
        if !same {
            self.trace(index, code);
        }
        self.lines[index].epoch = core.epoch;
    }

    fn trace(&mut self, index: usize, code: &[[u8; 8]]) {
        // A pair has at most four steps.
        if self.steps.len() + 4 * (LINE + 1) > STEPS * N {
            self.steps.clear();
            self.lines.fill(Line::UNKNOWN);
        }
        let first = self.steps.len();
        let mut line = Line::UNKNOWN;
        (line.pairs, line.cycles) = (0, 0);
        // The pairs that issue before each cycle, and the flag entries that
        // are current before each pair. Entry 3 is from before the line.
        let mut issued = [0; 4 * (LINE + 1)];
        let mut before = [[3; 2]; LINE + 2];
        let mut entry = 4;
        // When a division of the first pair completes.
        let mut done = u32::MAX;
        let mut branch = None;
        let mut open = false;
        let mut adjacent = None;
        for (n, word) in code[index..].iter().enumerate().take(LINE + 1) {
            let at = index + n;
            self.check(at, u64::from_le_bytes(*word));
            let Pair {
                upper,
                mut lower,
                mut up,
                mut low,
                kind,
                target,
            } = self.pairs[at];
            if kind & (SLOW | KICK | END) != 0
                || n != 0 && kind & DIVIDER != 0
                || kind & BRANCH != 0 && (open || at + 1 == code.len())
                || n == LINE && !open
            {
                break;
            }
            let [read, write] = self.lanes[at];
            let mut cycle = line.cycles;
            let mut writes = line.writes;
            while read & (writes[0] | writes[1] | writes[2]) != 0 {
                writes = [writes[1], writes[2], 0];
                cycle += 1;
            }
            if kind & QUOTIENT != 0 {
                if cycle >= done {
                    break;
                }
                line.quotient = [line.quotient[0].min(cycle as u8), cycle as u8];
                line.kind |= MEETS_DIVIDER;
            }
            let (hi, lo) = ((self.code[at] >> 32) as u32, self.code[at] as u32);
            if kind & DIVIDER != 0 {
                line.kind |= MEETS_DIVIDER | DIVIDES;
                done = match special(lo) {
                    0x3a => 13,
                    0x3b => u32::MAX,
                    _ => 7,
                };
            }
            issued[line.cycles as usize..=cycle as usize].fill(n);
            for early in &mut line.early[cycle.min(3) as usize..] {
                *early |= read;
            }
            line.writes = [writes[1], writes[2], write];
            line.cycles = cycle + 1;
            line.pairs = n as u8 + 1;
            line.interlock = kind & INTERLOCK != 0;

            // Flags by the entries that hold them.
            let view = Self::entries(&issued, &before, cycle);
            if kind & (READS_MAC | READS_CLIP) != 0 {
                low.d = view[usize::from(kind & READS_CLIP != 0)];
                if cycle < 3 {
                    line.kind |= LOOKS_BACK;
                }
            }
            before[n + 1] = before[n];
            if kind & (SETS_MAC | SETS_CLIP) != 0 {
                before[n + 1][usize::from(kind & SETS_CLIP != 0)] = entry;
                if kind & UPPER != 0 {
                    up.imm = entry.into();
                } else {
                    low.d = entry;
                }
                entry += 1;
            }

            // The upper half goes first if that spares the lower one a
            // detour, and the lower one does not read its result. Both
            // have different targets here.
            let mut commit = kind & COMMIT != 0;
            let mut order = [LOWER, UPPER];
            if commit
                && upper_target(hi) != Some(lo >> 11 & 31)
                && let Some((run, _)) = lower_op(lo, false)
            {
                lower = run;
                commit = false;
                order = [UPPER, LOWER];
            }
            if kind & BRANCH != 0 {
                branch = Some((self.steps.len(), at + 1, lo));
            }
            for half in order {
                if kind & half != 0 {
                    let (run, args) = if half == UPPER {
                        (upper, up)
                    } else {
                        (lower, low)
                    };
                    // Only join adjacent steps. Any upper operation,
                    // branch, delayed write or register fixup between
                    // the two advances the step index.
                    if half == LOWER && kind & FULL_TRANSFER != 0 && !commit {
                        let store = lo >> 25 == 1;
                        if adjacent == Some((store, self.steps.len())) {
                            let step = self.steps.last_mut().unwrap();
                            step.args.d = args.s;
                            step.args.mask = args.t;
                            step.args.imm = (step.args.imm & 0xffff) | args.imm << 16;
                            step.run = if store {
                                op!(two_transfers::<C, D, true>)
                            } else {
                                op!(two_transfers::<C, D, false>)
                            };
                            adjacent = None;
                            continue;
                        }
                        adjacent = Some((store, self.steps.len() + 1));
                    }
                    self.steps.push(Step { run, args });
                }
            }
            if commit {
                let args = Args {
                    t: target,
                    ..Args::default()
                };
                let run: Op<C, D> = op!(|v, r| v.vf[usize::from(r.t & 31)] = v.late);
                self.steps.push(Step { run, args });
            }
            if kind & IMMEDIATE != 0 {
                let args = Args {
                    imm: lo,
                    ..Args::default()
                };
                let run: Op<C, D> = op!(|v, r| v.i = r.imm);
                self.steps.push(Step { run, args });
            }
            if kind & ZEROED != 0 {
                let run: Op<C, D> = op!(|v, _| {
                    v.vi[0] = 0;
                    v.vf[0] = ZERO;
                });
                let args = Args::default();
                self.steps.push(Step { run, args });
            }
            if open {
                open = false;
                break;
            }
            open = kind & BRANCH != 0;
        }
        let end = |n| Self::entries(&issued, &before, line.cycles + n);
        for (n, [mac, clip]) in [end(0), end(1), end(2)].into_iter().enumerate() {
            line.tail[MAC][n] = mac;
            line.tail[CLIP][n] = clip;
        }
        line.next = ((index + usize::from(line.pairs)) % code.len()) as u16;
        if open {
            line.kind |= OPEN;
        } else if let Some((step, slot, word)) = branch {
            self.link(&mut line, step, slot as u16, word);
        }
        if line.cycles < 3 {
            line.kind |= SHORT | LOOKS_BACK;
        }
        // Numbers that are neither `APART` nor from an unknown line.
        self.count = self.count % (APART - 1) + 1;
        line.id = self.count;
        line.first = first as u32;
        line.steps = (self.steps.len() - first) as u16;
        if line.pairs == 0 {
            line.cycles = u32::MAX;
        }
        self.lines[index] = line;
    }

    /// The flag entries that a pair issued at `cycle` looks back at.
    fn entries(issued: &[usize], before: &[[u8; 2]], cycle: u32) -> [u8; 2] {
        match cycle.checked_sub(3) {
            Some(at) => before[issued[at as usize]],
            None => [cycle as u8; 2],
        }
    }

    /// Resolve the branch in front of the last pair of a line. That pair is
    /// its delay slot, and nothing in it depends on the PC.
    fn link(&mut self, line: &mut Line, step: usize, slot: u16, word: u32) {
        let target = slot.wrapping_add(((word << 21) as i32 >> 21) as u16) % (C / 8) as u16;
        let args = &mut self.steps[step].args;
        args.imm = target.into();
        let run: Op<C, D> = match word >> 25 {
            0x20 => {
                self.steps.remove(step);
                line.next = target;
                return;
            }
            0x21 => {
                line.next = target;
                args.imm = (slot + 1).into();
                op!(|v, r| set(v, r.t, r.imm as u16))
            }
            0x24 => op!(|v, r| v.pc = v.vi[usize::from(r.s & 15)] % (C / 8) as u16),
            0x25 => {
                args.imm = (slot + 1).into();
                op!(|v, r| {
                    v.pc = v.vi[usize::from(r.s & 15)] % (C / 8) as u16;
                    set(v, r.t, r.imm as u16);
                })
            }
            op => branch_op::<C, D, true>(op),
        };
        self.steps[step].run = run;
    }
}

fn upper_function(hi: u32) -> u32 {
    if hi & 63 >= 60 { special(hi) } else { hi & 63 }
}
/// Conversions, ABS, MAX, MINI and CLIP leave MAC and STATUS intact.
#[inline(always)]
pub(super) fn sets_mac(hi: u32) -> bool {
    !matches!(upper_function(hi), 0x10..=0x17 | 0x1d | 0x1f | 0x2b | 0x2f)
}
/// The VF that an upper instruction replaces.
fn upper_target(hi: u32) -> Option<u32> {
    match (hi & 63 >= 60, special(hi)) {
        (false, _) => Some(hi >> 6 & 31),
        (true, 0x10..=0x17 | 0x1d) => Some(hi >> 16 & 31),
        _ => None,
    }
}
/// Whether a lower instruction can write to VI00.
fn replaces_zero(lo: u32) -> bool {
    let [s, t, d] = [11, 16, 6].map(|at| lo >> at & 15 == 0);
    match lo >> 25 {
        0 | 1 | 5 | 0x10..=0x13 | 0x15 | 0x20 | 0x24 | 0x28 | 0x29 | 0x2c..=0x2f => false,
        0x40 if lo & 63 >= 60 => match special(lo) {
            0x30 | 0x31 | 0x38..=0x3b | 0x3d | 0x3f | 0x64 | 0x6c => false,
            0x34 | 0x36 => s,
            _ => t,
        },
        0x40 if lo & 63 != 0x32 => d,
        _ => t,
    }
}

impl<const C: usize, const D: usize> Pair<C, D> {
    /// With the VF lanes that the pair reads, and those it leaves pending.
    fn decode(code: u64) -> (Self, [u128; 2]) {
        let hi = (code >> 32) as u32;
        let lo = code as u32;
        let immediate = hi >> 31 != 0;
        let access = Access::decode(hi, lo);
        let nop = hi & 0x7ff == 0x2ff;
        let mut kind = 0;
        if hi & (1 << 30) != 0 {
            kind |= END;
        }
        if hi & (1 << 29) != 0 {
            kind |= INTERLOCK;
        }
        // A cached line must not issue past a D or T stop. Check
        // the live DE/TE bits on issue, even after a cache hit.
        if hi & (3 << 27) != 0 {
            kind |= SLOW;
        }
        let lanes = [access.read, access.write];
        let mut entry = Self {
            upper: |_, _, _, mac| mac,
            lower: |_, _, _, mac| mac,
            up: Args::default(),
            low: Args::default(),
            kind,
            target: access.target as u8,
        };
        if !nop {
            match upper_op(hi) {
                Some((run, args)) => {
                    entry.upper = run;
                    entry.up = args;
                    entry.kind |= UPPER;
                }
                None => entry.kind |= SLOW,
            }
            entry.kind |= match upper_function(hi) {
                0x1f if hi & 63 >= 60 => SETS_CLIP,
                0x1c | 0x20 | 0x21 | 0x24 | 0x25 => QUOTIENT,
                _ => 0,
            };
            if sets_mac(hi) {
                entry.kind |= SETS_MAC;
            }
            if upper_target(hi) == Some(0) {
                entry.kind |= ZEROED;
            }
        }
        if immediate {
            entry.kind |= IMMEDIATE;
            return (entry, lanes);
        }
        entry.kind |= match lo >> 25 {
            0x20 | 0x21 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2c..=0x2f => BRANCH,
            0x10 | 0x12 | 0x13 | 0x1c => READS_CLIP,
            0x11 => SETS_CLIP,
            0x14 | 0x16 | 0x17 => READS_MAC | STATUS,
            0x18 | 0x1a | 0x1b => READS_MAC,
            // Lines have no place for the flags of the divider.
            0x15 if lo >> 21 & 1 != 0 || lo & 0x400 != 0 => SLOW,
            0x15 => SETS_MAC | STATUS,
            0x40 if lo & 63 >= 60 && (0x38..=0x3b).contains(&special(lo)) => DIVIDER,
            _ => 0,
        };
        // Both halves see the previous registers. The lower one runs first,
        // so only its own result may have to wait.
        let dst = access.target;
        let lost = access.discard || dst == 0;
        let defer = lost || !nop && (hi >> 11 & 31 == dst || hi >> 16 & 31 == dst);
        if lo == 0x8000033c || lo >> 25 == 0x40 && lo & 0x7ff == 0x3bf {
            // MOVE without lanes, or WAITQ.
        } else if lo >> 25 == 0x40 && lo & 0x7ff == 0x6fc {
            entry.kind |= KICK;
            entry.low.s = (lo >> 11 & 31) as u8;
        } else if !nop && matches!(lo >> 25, 0x11 | 0x15) {
            // FCSET and FSSET override the flags of the upper half.
            entry.kind |= SLOW;
        } else if let Some((run, args)) = lower_op(lo, defer) {
            entry.lower = run;
            entry.low = args;
            entry.kind |= LOWER;
            if args.mask == 15 && (lo >> 25 == 1 || lo >> 25 == 0 && !lost) {
                entry.kind |= FULL_TRANSFER;
            }
            if defer && !lost {
                entry.kind |= COMMIT;
            }
            if replaces_zero(lo) {
                entry.kind |= ZEROED;
            }
        } else {
            entry.kind |= SLOW;
        }
        (entry, lanes)
    }
}

const VECTOR: u8 = 0;
const LANE: u8 = 1;
const Q: u8 = 2;
const I: u8 = 3;

/// The function and operands of an upper or macro instruction. None if the
/// encoding is reserved.
#[inline(always)]
pub(super) fn upper_op<const C: usize, const D: usize>(w: u32) -> Option<(Op<C, D>, Args)> {
    let op = w & 63;
    let t = (w >> 16 & 31) as u8;
    let mut args = Args {
        s: (w >> 11 & 31) as u8,
        t,
        d: (w >> 6 & 31) as u8,
        mask: (w >> 21 & 15) as u8,
        imm: UNSEEN.into(),
    };
    macro_rules! family {
        ($f:expr, $src:expr) => {
            if op >= 60 {
                arith::<C, D, { $f }, { $src }, true>
            } else {
                arith::<C, D, { $f }, { $src }, false>
            }
        };
    }
    let f = if op >= 60 { special(w) } else { op };
    if f < 0x1c && !(0x10..0x18).contains(&f) || op < 60 && (0x10..0x18).contains(&f) {
        args.t = t << 2 | (f & 3) as u8;
    }
    let run: Op<C, D> = match (f, op >= 60) {
        (0..=3, _) => family!(ADD, LANE),
        (4..=7, _) => family!(SUB, LANE),
        (8..=0xb, _) => family!(MADD, LANE),
        (0xc..=0xf, _) => family!(MSUB, LANE),
        (0x18..=0x1b, _) => family!(MUL, LANE),
        (0x1c, _) => family!(MUL, Q),
        (0x1e, _) => family!(MUL, I),
        (0x20, _) => family!(ADD, Q),
        (0x21, _) => family!(MADD, Q),
        (0x22, _) => family!(ADD, I),
        (0x23, _) => family!(MADD, I),
        (0x24, _) => family!(SUB, Q),
        (0x25, _) => family!(MSUB, Q),
        (0x26, _) => family!(SUB, I),
        (0x27, _) => family!(MSUB, I),
        (0x28, _) => family!(ADD, VECTOR),
        (0x29, _) => family!(MADD, VECTOR),
        (0x2a, _) => family!(MUL, VECTOR),
        (0x2c, _) => family!(SUB, VECTOR),
        (0x2d, _) => family!(MSUB, VECTOR),
        (0x2e, true) => outer::<C, D, true>,
        (0x2e, false) => outer::<C, D, false>,
        (0x10..=0x13, false) => op!(limit::<C, D, LANE, false>),
        (0x14..=0x17, false) => op!(limit::<C, D, LANE, true>),
        (0x1d, false) => op!(limit::<C, D, I, false>),
        (0x1f, false) => op!(limit::<C, D, I, true>),
        (0x2b, false) => op!(limit::<C, D, VECTOR, false>),
        (0x2f, false) => op!(limit::<C, D, VECTOR, true>),
        (_, true) => convert_op(f)?,
        _ => return None,
    };
    Some((run, args))
}

#[inline(always)]
fn convert_op<const C: usize, const D: usize>(f: u32) -> Option<Op<C, D>> {
    Some(match f {
        0x10 => op!(|v, r| convert(v, r, from_integer::<0>)),
        0x11 => op!(|v, r| convert(v, r, from_integer::<4>)),
        0x12 => op!(|v, r| convert(v, r, from_integer::<12>)),
        0x13 => op!(|v, r| convert(v, r, from_integer::<15>)),
        0x14 => op!(|v, r| convert(v, r, to_integer::<0>)),
        0x15 => op!(|v, r| convert(v, r, to_integer::<4>)),
        0x16 => op!(|v, r| convert(v, r, to_integer::<12>)),
        0x17 => op!(|v, r| convert(v, r, to_integer::<15>)),
        0x1d => op!(|v, r| convert(v, r, magnitude)),
        0x1f => op!(|v, r| {
            let w = v.vf[usize::from(r.t & 31)][3];
            let flags = clip(load(&v.vf[usize::from(r.s & 31)]), w);
            v.flags.clip = (v.flags.clip << 6 | flags) & 0xffffff;
            v.seen[CLIP][(r.imm & 63) as usize] = v.flags.clip;
        }),
        0x2f => op!(|_, _| ()),
        _ => return None,
    })
}

#[inline(always)]
fn operand<const C: usize, const D: usize, const SRC: u8>(v: &VuCore<C, D>, r: Args) -> Quad {
    match SRC {
        VECTOR => load(&v.vf[usize::from(r.t & 31)]),
        LANE => splat(v.vf.as_flattened()[usize::from(r.t & 127)]),
        Q => splat(v.q),
        _ => splat(v.i),
    }
}
#[inline(always)]
fn put(to: &mut [u32; 4], mask: u8, value: Quad) {
    let mask = load(&MASKS[usize::from(mask & 15)]);
    store(select(mask, value, load(to)), to);
}

/// Store the enabled lanes of a result, and its flags.
#[inline(always)]
fn finish<const C: usize, const D: usize, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    before: u32,
    (value, mac): (Quad, u16),
) -> u32 {
    let mask = nonzero(load(&WEIGHTS[usize::from(r.mask & 15)]));
    // The caller restores VF00.
    let to = if ACC {
        &mut v.acc
    } else {
        &mut v.vf[usize::from(r.d & 31)]
    };
    store(select(mask, value, load(to)), to);
    let mac = since(before, mac);
    v.seen[MAC][(r.imm & 63) as usize] = mac;
    mac
}
fn arith<const C: usize, const D: usize, const F: u8, const SRC: u8, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    rest: &[Step<C, D>],
    mac: u32,
) -> u32 {
    let x = load(&v.vf[usize::from(r.s & 31)]);
    let y = operand::<C, D, SRC>(v, r);
    let weights = load(&WEIGHTS[usize::from(r.mask & 15)]);
    let Some(result) = arithmetic::<F>(x, y, load(&v.acc), weights, SRC != VECTOR) else {
        return arith_exact::<C, D, F, SRC, ACC>(v, r, rest, mac);
    };
    let mac = finish::<C, D, ACC>(v, r, mac, result);
    go(v, rest, mac)
}
/// Starts over, so that the common case keeps no operands for it.
#[cold]
#[inline(never)]
fn arith_exact<const C: usize, const D: usize, const F: u8, const SRC: u8, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    rest: &[Step<C, D>],
    mac: u32,
) -> u32 {
    let x = load(&v.vf[usize::from(r.s & 31)]);
    let y = operand::<C, D, SRC>(v, r);
    let mac = finish_exact::<C, D, F, ACC>(v, r, mac, x, y);
    go(v, rest, mac)
}
#[inline(always)]
fn finish_exact<const C: usize, const D: usize, const F: u8, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    before: u32,
    x: Quad,
    y: Quad,
) -> u32 {
    let [mut a, mut b] = [[0; 4]; 2];
    store(x, &mut a);
    store(y, &mut b);
    let (value, mac) = exact::<F>(a, b, v.acc, r.mask);
    finish::<C, D, ACC>(v, r, before, (load(&value), mac))
}
// OPMULA and OPMSUB
fn outer<const C: usize, const D: usize, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    rest: &[Step<C, D>],
    mac: u32,
) -> u32 {
    let x = yzxy(load(&v.vf[usize::from(r.s & 31)]));
    let y = zxyz(load(&v.vf[usize::from(r.t & 31)]));
    let weights = load(&WEIGHTS[usize::from(r.mask & 15)]);
    let acc = load(&v.acc);
    let result = if ACC {
        arithmetic::<MUL>(x, y, acc, weights, false)
    } else {
        arithmetic::<MSUB>(x, y, acc, weights, false)
    };
    let Some(result) = result else {
        return outer_exact::<C, D, ACC>(v, r, rest, mac);
    };
    let mac = finish::<C, D, ACC>(v, r, mac, result);
    go(v, rest, mac)
}
#[cold]
#[inline(never)]
fn outer_exact<const C: usize, const D: usize, const ACC: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    rest: &[Step<C, D>],
    mac: u32,
) -> u32 {
    let x = yzxy(load(&v.vf[usize::from(r.s & 31)]));
    let y = zxyz(load(&v.vf[usize::from(r.t & 31)]));
    let mac = if ACC {
        finish_exact::<C, D, MUL, true>(v, r, mac, x, y)
    } else {
        finish_exact::<C, D, MSUB, false>(v, r, mac, x, y)
    };
    go(v, rest, mac)
}
#[inline(always)]
fn limit<const C: usize, const D: usize, const SRC: u8, const MIN: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let x = load(&v.vf[usize::from(r.s & 31)]);
    let value = extreme::<MIN>(x, operand::<C, D, SRC>(v, r));
    put(&mut v.vf[usize::from(r.d & 31)], r.mask, value);
}
#[inline(always)]
fn convert<const C: usize, const D: usize>(
    v: &mut VuCore<C, D>,
    r: Args,
    f: impl FnOnce(Quad) -> Quad,
) {
    let value = f(load(&v.vf[usize::from(r.s & 31)]));
    put(&mut v.vf[usize::from(r.t & 31)], r.mask, value);
}

/// The function and operands of a common lower instruction.
fn lower_op<const C: usize, const D: usize>(w: u32, defer: bool) -> Option<(Op<C, D>, Args)> {
    let op = w >> 25;
    let sub = special(w);
    let mut args = Args {
        s: (w >> 11 & 31) as u8,
        t: (w >> 16 & 31) as u8,
        d: (w >> 6 & 15) as u8,
        mask: (w >> 21 & 15) as u8,
        imm: ((w << 21) as i32 >> 21) as u32,
    };
    macro_rules! vector {
        ($f:ident $(, $arg:expr)*) => {
            if defer {
                op!($f::<C, D, $({ $arg },)* true>)
            } else {
                op!($f::<C, D, $({ $arg },)* false>)
            }
        };
    }
    // Select the full-width transfer once at decode. A full LQ has
    // no dependency on the old target. The upper half can still
    // need that register, so keep the usual deferred writeback.
    macro_rules! quad {
        ($mode:literal, $load:expr) => {
            match ($load, args.mask == 15) {
                (true, true) => vector!(lq, $mode, true),
                (true, false) => vector!(lq, $mode, false),
                (false, true) => op!(sq::<C, D, $mode, true>),
                (false, false) => op!(sq::<C, D, $mode, false>),
            }
        };
    }
    let run: Op<C, D> = match op {
        0 | 1 => quad!(0, op == 0),
        4 | 5 => {
            if op == 5 {
                op!(isw::<C, D>)
            } else {
                // The last enabled lane decides.
                if args.mask == 0 {
                    return None;
                }
                args.d = 4 * (3 - args.mask.trailing_zeros() as u8);
                op!(ilw::<C, D>)
            }
        }
        8 | 9 => {
            let n = (w >> 10 & 0x7800) | (w & 2047);
            args.imm = if op == 8 { n } else { n.wrapping_neg() };
            op!(iaddi::<C, D>)
        }
        // The pair at hand looks back at entry 0. A line decides for itself.
        0x10..=0x13 => {
            args.imm = w & 0xffffff;
            args.d = if op == 0x11 { UNSEEN } else { 0 };
            match op {
                0x10 => op!(|v, r| flag(v, v.clip_seen(r) == r.imm)),
                0x11 => op!(|v, r| {
                    v.flags.clip = r.imm;
                    v.seen[CLIP][usize::from(r.d & 63)] = r.imm;
                }),
                0x12 => op!(|v, r| flag(v, v.clip_seen(r) & r.imm != 0)),
                _ => op!(|v, r| flag(v, (v.clip_seen(r) | r.imm) & 0xffffff == 0xffffff)),
            }
        }
        0x14..=0x17 => {
            args.imm = (w >> 10 & 0x800) | (w & 0x7ff);
            args.d = if op == 0x15 { UNSEEN } else { 0 };
            match op {
                0x15 => |v, r, rest, mac| {
                    let mac = mac & 0xffff | sticky(r.imm as u16);
                    v.seen[MAC][usize::from(r.d & 63)] = mac;
                    go(v, rest, mac)
                },
                0x14 => op!(|v, r| set(v, r.t, u16::from(v.status_seen(r) == r.imm as u16))),
                0x16 => op!(|v, r| set(v, r.t, v.status_seen(r) & r.imm as u16)),
                _ => op!(|v, r| set(v, r.t, v.status_seen(r) | r.imm as u16)),
            }
        }
        0x18 | 0x1a | 0x1b => {
            args.d = 0;
            match op {
                0x18 => op!(|v, r| {
                    let a = v.vi[usize::from(r.s & 15)];
                    set(v, r.t, u16::from(a == v.mac_seen(r)));
                }),
                0x1a => op!(|v, r| set(v, r.t, v.vi[usize::from(r.s & 15)] & v.mac_seen(r))),
                _ => op!(|v, r| set(v, r.t, v.vi[usize::from(r.s & 15)] | v.mac_seen(r))),
            }
        }
        0x1c => {
            args.d = 0;
            op!(|v, r| set(v, r.t, v.clip_seen(r) as u16 & 4095))
        }
        0x20 => op!(jump::<C, D, false, false>),
        0x21 => op!(jump::<C, D, false, true>),
        0x24 => op!(jump::<C, D, true, false>),
        0x25 => op!(jump::<C, D, true, true>),
        0x28 | 0x29 | 0x2c..=0x2f => branch_op::<C, D, false>(op),
        0x40 if w & 63 >= 60 => {
            // FDIV and MTIR select one lane of each operand.
            let (fs, ft) = (w >> 21 & 3, w >> 23 & 3);
            match sub {
                0x30 => vector!(give, MOVE),
                0x31 => vector!(give, ROTATE),
                0x3d => vector!(give, INTEGER),
                0x64 => vector!(give, P),
                0x34 | 0x35 => quad!(1, sub == 0x34),
                0x36 | 0x37 => quad!(2, sub == 0x36),
                0x38..=0x3a => {
                    args.s = args.s << 2 | fs as u8;
                    args.t = args.t << 2 | ft as u8;
                    match sub {
                        0x38 => op!(|v, r| divide(v, r, 7, |x, y| x / y)),
                        0x39 => op!(|v, r| divide(v, r, 7, |_, y| sqrt(y))),
                        _ => op!(|v, r| divide(v, r, 13, |x, y| x / sqrt(y))),
                    }
                }
                0x3c => {
                    args.s = args.s << 2 | fs as u8;
                    op!(|v, r| {
                        let bits = v.vf.as_flattened()[usize::from(r.s & 127)];
                        set(v, r.t, bits as u16)
                    })
                }
                0x3e if args.mask != 0 => {
                    args.imm = 0;
                    args.d = 4 * (3 - args.mask.trailing_zeros() as u8);
                    op!(ilw::<C, D>)
                }
                0x3f => {
                    args.imm = 0;
                    op!(isw::<C, D>)
                }
                0x68 => op!(|v, r| set(v, r.t, v.top)),
                0x69 => op!(|v, r| set(v, r.t, v.itop)),
                _ => return None,
            }
        }
        0x40 => match w & 63 {
            0x30 => op!(|v, r| alu(v, r, u16::wrapping_add)),
            0x31 => op!(|v, r| alu(v, r, u16::wrapping_sub)),
            0x32 => {
                args.imm = ((w << 21) as i32 >> 27) as u32;
                op!(iaddi::<C, D>)
            }
            0x34 => op!(|v, r| alu(v, r, |a, b| a & b)),
            0x35 => op!(|v, r| alu(v, r, |a, b| a | b)),
            _ => return None,
        },
        _ => return None,
    };
    Some((run, args))
}

// VI00 is constant. The caller clears it afterwards.
#[inline(always)]
fn set<const C: usize, const D: usize>(v: &mut VuCore<C, D>, r: u8, value: u16) {
    v.vi[usize::from(r & 15)] = value;
}
#[inline(always)]
fn flag<const C: usize, const D: usize>(v: &mut VuCore<C, D>, value: bool) {
    set(v, 1, u16::from(value))
}
#[inline(always)]
fn alu<const C: usize, const D: usize>(
    v: &mut VuCore<C, D>,
    r: Args,
    f: impl FnOnce(u16, u16) -> u16,
) {
    let a = v.vi[usize::from(r.s & 15)];
    let b = v.vi[usize::from(r.t & 15)];
    set(v, r.d, f(a, b))
}
#[inline(always)]
fn iaddi<const C: usize, const D: usize>(v: &mut VuCore<C, D>, r: Args) {
    let a = v.vi[usize::from(r.s & 15)];
    set(v, r.t, a.wrapping_add(r.imm as u16))
}
const EQUAL: u8 = 0;
const UNEQUAL: u8 = 1;
const BELOW: u8 = 2;
const ABOVE: u8 = 3;
const NOT_ABOVE: u8 = 4;
const NOT_BELOW: u8 = 5;
/// With `SLOT`, for a line that contains the delay slot. The PC is then
/// already behind it, and the operand is the target.
fn branch_op<const C: usize, const D: usize, const SLOT: bool>(op: u32) -> Op<C, D> {
    match op {
        0x28 => op!(branch::<C, D, EQUAL, SLOT>),
        0x29 => op!(branch::<C, D, UNEQUAL, SLOT>),
        0x2c => op!(branch::<C, D, BELOW, SLOT>),
        0x2d => op!(branch::<C, D, ABOVE, SLOT>),
        0x2e => op!(branch::<C, D, NOT_ABOVE, SLOT>),
        _ => op!(branch::<C, D, NOT_BELOW, SLOT>),
    }
}
#[inline(always)]
fn branch<const C: usize, const D: usize, const IF: u8, const SLOT: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let a = v.vi[usize::from(r.s & 15)];
    let b = v.vi[usize::from(r.t & 15)];
    let taken = match IF {
        EQUAL => a == b,
        UNEQUAL => a != b,
        BELOW => (a as i16) < 0,
        ABOVE => a as i16 > 0,
        NOT_ABOVE => a as i16 <= 0,
        _ => a as i16 >= 0,
    };
    if SLOT {
        // The host can predict this better than the operands arrive.
        if taken {
            v.pc = r.imm as u16;
        }
    } else {
        // The PC already points at the delay slot.
        v.branch = taken.then_some(v.pc.wrapping_add(r.imm as u16));
    }
}
#[inline(always)]
fn jump<const C: usize, const D: usize, const REGISTER: bool, const LINK: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let a = v.vi[usize::from(r.s & 15)];
    v.branch = Some(if REGISTER {
        a
    } else {
        v.pc.wrapping_add(r.imm as u16)
    });
    if LINK {
        set(v, r.t, v.pc.wrapping_add(1));
    }
}
#[inline(always)]
fn divide<const C: usize, const D: usize>(
    v: &mut VuCore<C, D>,
    r: Args,
    cycles: u8,
    f: impl FnOnce(f64, f64) -> f64,
) {
    let lanes = v.vf.as_flattened();
    let x = unpack(lanes[usize::from(r.s & 127)]);
    let y = unpack(lanes[usize::from(r.t & 127)]);
    v.division = Some((cycles, pack(f(x, y))));
}

#[inline(always)]
fn result<const C: usize, const D: usize, const DEFER: bool, const FULL: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
    value: Quad,
) {
    let to = &mut v.vf[usize::from(r.t & 31)];
    let value = if FULL {
        value
    } else {
        let mask = load(&MASKS[usize::from(r.mask & 15)]);
        select(mask, value, load(to))
    };
    store(value, if DEFER { &mut v.late } else { to });
}
const MOVE: u8 = 0;
const ROTATE: u8 = 1;
const INTEGER: u8 = 2;
const P: u8 = 3;
#[inline(always)]
fn give<const C: usize, const D: usize, const KIND: u8, const DEFER: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let value = match KIND {
        MOVE => load(&v.vf[usize::from(r.s & 31)]),
        ROTATE => rotate(load(&v.vf[usize::from(r.s & 31)])),
        INTEGER => splat(v.vi[usize::from(r.s & 15)] as i16 as u32),
        _ => splat(v.p),
    };
    result::<C, D, DEFER, false>(v, r, value)
}

// Modes 1 and 2 increment after, or decrement before the access.
#[inline(always)]
fn address<const C: usize, const D: usize, const MODE: u8>(
    v: &mut VuCore<C, D>,
    base: u8,
    imm: u32,
) -> usize {
    let base = &mut v.vi[usize::from(base & 15)];
    let at = match MODE {
        0 => base.wrapping_add(imm as u16),
        1 => {
            let at = *base;
            *base = at.wrapping_add(1);
            at
        }
        _ => {
            *base = base.wrapping_sub(1);
            *base
        }
    };
    usize::from(at) % (D / 16)
}
#[inline(always)]
fn lq<const C: usize, const D: usize, const MODE: u8, const FULL: bool, const DEFER: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let at = address::<C, D, MODE>(v, r.s, r.imm);
    v.log::<false>(at);
    let value = load_bytes(&v.data.as_chunks::<16>().0[at]);
    result::<C, D, DEFER, FULL>(v, r, value)
}
#[inline(always)]
fn write<const C: usize, const D: usize, const FULL: bool>(
    v: &mut VuCore<C, D>,
    at: usize,
    mask: u8,
    value: Quad,
) {
    // The first store since a mark always preserves the original quadword.
    v.log::<true>(at);
    let to = &mut v.data.as_chunks_mut::<16>().0[at];
    if FULL {
        store_bytes(value, to);
    } else {
        let mask = load(&MASKS[usize::from(mask & 15)]);
        store_bytes(select(mask, value, load_bytes(to)), to);
    }
}
#[inline(always)]
fn sq<const C: usize, const D: usize, const MODE: u8, const FULL: bool>(
    v: &mut VuCore<C, D>,
    r: Args,
) {
    let at = address::<C, D, MODE>(v, r.t, r.imm);
    let value = load(&v.vf[usize::from(r.s & 31)]);
    write::<C, D, FULL>(v, at, r.mask, value);
}
// A full immediate transfer needs two registers and a signed offset
// in the low halfword. The unused fields hold the second transfer.
// The line still accounts for both issue cycles and their hazards.
// Preserve access order and both undo log entries, even on aliases.
#[inline(always)]
fn two_transfers<const C: usize, const D: usize, const STORE: bool>(v: &mut VuCore<C, D>, a: Args) {
    let b = Args {
        s: a.d,
        t: a.mask,
        imm: a.imm >> 16,
        ..Args::default()
    };
    if STORE {
        sq::<C, D, 0, true>(v, a);
        sq::<C, D, 0, true>(v, b);
    } else {
        lq::<C, D, 0, true, false>(v, a);
        lq::<C, D, 0, true, false>(v, b);
    }
}
#[inline(always)]
fn isw<const C: usize, const D: usize>(v: &mut VuCore<C, D>, r: Args) {
    let at = address::<C, D, 0>(v, r.s, r.imm);
    let value = splat(v.vi[usize::from(r.t & 15)].into());
    write::<C, D, false>(v, at, r.mask, value);
}
#[inline(always)]
fn ilw<const C: usize, const D: usize>(v: &mut VuCore<C, D>, r: Args) {
    let at = address::<C, D, 0>(v, r.s, r.imm);
    v.log::<false>(at);
    let lane = usize::from(r.d & 12);
    let quad = &v.data.as_chunks::<16>().0[at];
    set(v, r.t, u16::from_le_bytes([quad[lane], quad[lane + 1]]))
}

impl<const C: usize, const D: usize> VuCore<C, D> {
    /// The flag words that a lower instruction looks back at.
    #[inline(always)]
    fn mac_seen(&self, r: Args) -> u16 {
        self.seen[MAC][usize::from(r.d & 63)] as u16
    }
    #[inline(always)]
    fn status_seen(&self, r: Args) -> u16 {
        status(self.seen[MAC][usize::from(r.d & 63)])
    }
    #[inline(always)]
    fn clip_seen(&self, r: Args) -> u32 {
        self.seen[CLIP][usize::from(r.d & 63)]
    }

    /// Issue until the cycle limit, an XGKICK, an exception or the end of
    /// the microprogram. A stalled pipeline still consumes one cycle. With
    /// `HOLD`, stop in front of the XGKICK instead.
    #[inline(always)]
    pub(super) fn run<const N: usize, const HOLD: bool>(
        &mut self,
        cache: &mut PairCache<C, D, N>,
        limit: u32,
    ) -> (u32, Result<Option<u16>, u8>) {
        let mut elapsed = 0;
        while elapsed < limit && self.running {
            // Lines need an entry for every address.
            if N == C / 8 && self.branch.is_none() && !self.end && usize::from(self.pc) < C / 8 {
                // The divider uses signed deadlines. Keep even an unlimited
                // request below the sentinel for pairs that must issue alone.
                let budget = (limit - elapsed).min(i32::MAX as u32);
                // A known line that cannot fit will return zero. Keep the
                // rotating pipeline for the single pair instead of copying
                // flags and pending writes into line order and back.
                let line = &cache.lines[usize::from(self.pc) % N];
                if line.epoch != self.epoch || line.cycles <= budget {
                    elapsed += self.lines(cache, budget);
                    if elapsed == limit {
                        break;
                    }
                }
            }
            let index = usize::from(self.pc) % (C / 8);
            let code = u64::from_le_bytes(self.code.as_chunks::<8>().0[index]);
            cache.check(index, code);
            let pair = &cache.pairs[index % N];
            if pair.kind & (SLOW | STATUS | KICK) != 0 {
                if HOLD && pair.kind & KICK != 0 {
                    break;
                }
                if pair.kind & (SLOW | STATUS) != 0 {
                    elapsed += 1;
                    let event = self.step_scalar();
                    if event != Ok(None) {
                        return (elapsed, event);
                    }
                    continue;
                }
            }
            elapsed += 1;
            // Advance on stalls too. At issue the newest result is from
            // cycle N-1, so three more stages expose N-4 to the lower op.
            let slot = self.head;
            self.head = if slot == 2 { 0 } else { slot + 1 };
            let busy = self.pending[0] | self.pending[1] | self.pending[2];
            let visible = core::mem::replace(&mut self.flag_pipe[slot], self.flags);
            if let Some((n, q)) = self.division {
                if n <= 1 {
                    self.q = q;
                    self.division = None;
                } else {
                    self.division = Some((n - 1, q));
                    if pair.kind & DIVIDER != 0 {
                        self.pending[slot] = 0;
                        continue;
                    }
                }
            }
            let [read, write] = cache.lanes[index % N];
            if read & busy != 0 {
                self.pending[slot] = 0;
                continue;
            }
            self.pending[slot] = write;
            self.m_bit = pair.kind & INTERLOCK != 0;
            self.seen[MAC][0] = visible.since;
            self.seen[CLIP][0] = visible.clip;
            let target = self.branch.take();
            self.pc = self.pc.wrapping_add(1);
            if pair.kind & LOWER != 0 {
                (pair.lower)(self, pair.low, &[], 0);
            }
            if pair.kind & UPPER != 0 {
                self.flags.since = (pair.upper)(self, pair.up, &[], self.flags.since);
                if pair.kind & SETS_MAC != 0 {
                    self.flags.odd &= !15;
                }
            }
            if pair.kind & COMMIT != 0 {
                self.vf[usize::from(pair.target & 31)] = self.late;
            } else if pair.kind & IMMEDIATE != 0 {
                self.i = code as u32;
            }
            self.vi[0] = 0;
            self.vf[0] = ZERO;
            if let Some(pc) = target {
                self.pc = pc;
            }
            self.pc %= (C / 8) as u16;
            self.running = !self.end;
            self.end = pair.kind & END != 0;
            if pair.kind & KICK != 0 {
                return (elapsed, Ok(Some(self.vi[usize::from(pair.low.s & 15)])));
            }
        }
        (elapsed, Ok(None))
    }

    /// Issue whole lines for at most `limit` cycles, and return those they
    /// took. The next pair may have to go on its own.
    #[inline(never)]
    fn lines<const N: usize>(&mut self, cache: &mut PairCache<C, D, N>, limit: u32) -> u32 {
        // The first entries of `seen` are the flag pipe, oldest first.
        self.canonicalize();
        let mut mac = self.flags.since;
        let mut odd = self.flags.odd;
        for (at, flags) in self.flag_pipe.iter().enumerate() {
            self.seen[MAC][at] = flags.since;
            self.seen[CLIP][at] = flags.clip;
            odd |= flags.odd;
        }
        if odd != 0 {
            return 0;
        }
        let epoch = self.epoch;
        let mut left = limit;
        // The cycles left when a division completes, and its result.
        let mut division = self
            .division
            .take()
            .map(|(n, q)| (left as i32 - (i32::from(n) - 1).max(0), q));
        // The line that has just issued. Its results stay pending in there
        // until something needs them, or the pipeline moves without a line.
        let mut last: Option<usize> = None;
        // Its number, which remains when the results have moved on.
        let mut after = APART;
        loop {
            let index = usize::from(self.pc) % (C / 8) % N;
            if cache.lines[index].epoch != epoch {
                if let Some(last) = last.take() {
                    self.settle(&cache.lines[last]);
                }
                cache.confirm(index, self);
            }
            let line = &cache.lines[index];
            let Line { cycles, kind, .. } = *line;
            if cycles > left {
                break;
            }
            if line.after != after {
                let [a, b, c] = last.map_or(self.pending, |last| cache.lines[last].writes);
                let [first, second, third] = line.early;
                if first & a | second & b | third & c != 0 {
                    let wait = if first & c != 0 {
                        3
                    } else if first & b != 0 {
                        2
                    } else if first & a != 0 {
                        1
                    } else {
                        // A later pair has to wait after the first has gone.
                        break;
                    };
                    if let Some(last) = last.take() {
                        self.settle(&cache.lines[last]);
                    }
                    let wait = left.min(wait);
                    self.wait(wait, mac);
                    left -= wait;
                    continue;
                }
                if last.is_some() {
                    cache.lines[index].after = after;
                }
            }
            let line = &cache.lines[index];
            if kind & (MEETS_DIVIDER | LOOKS_BACK) != 0 {
                if kind & MEETS_DIVIDER != 0
                    && let Some((at, q)) = division
                {
                    let due = left as i32 - at;
                    let [first, end] = line.quotient.map(i32::from);
                    if due <= 0 || kind & DIVIDES == 0 && due <= first {
                        self.q = q;
                        division = None;
                    } else if kind & DIVIDES != 0 {
                        if let Some(last) = last.take() {
                            self.settle(&cache.lines[last]);
                        }
                        let wait = left.min(due as u32);
                        self.wait(wait, mac);
                        left -= wait;
                        continue;
                    } else if due <= end {
                        // It arrives between two readers.
                        break;
                    }
                }
                if kind & LOOKS_BACK != 0
                    && let Some(last) = last
                {
                    self.settle(&cache.lines[last]);
                }
            }
            self.seen[MAC][3] = mac;
            self.seen[CLIP][3] = self.flags.clip;
            // Only a branch in the line reads or replaces the PC.
            self.pc = line.next;
            let steps = &cache.steps[line.first as usize..][..usize::from(line.steps)];
            mac = go(self, steps, mac);
            last = Some(index);
            after = line.id;
            if kind & (DIVIDES | SHORT | OPEN) != 0 {
                if kind & DIVIDES != 0 {
                    division = self
                        .division
                        .take()
                        .map(|(n, q)| (left as i32 - i32::from(n), q));
                }
                if kind & SHORT != 0 {
                    let [_, b, c] = self.pending;
                    self.settle(line);
                    self.pending[0] |= if cycles == 1 { b } else { c };
                    self.pending[1] |= if cycles == 1 { c } else { 0 };
                    self.m_bit = line.interlock;
                    last = None;
                }
                if kind & OPEN != 0 {
                    left -= cycles;
                    break;
                }
            }
            left -= cycles;
        }
        if let Some(last) = last {
            self.settle(&cache.lines[last]);
        }
        for (at, flags) in self.flag_pipe.iter_mut().enumerate() {
            flags.since = self.seen[MAC][at];
            flags.clip = self.seen[CLIP][at];
        }
        self.flags.since = mac;
        if let Some((at, q)) = division {
            let due = left as i32 - at;
            if due < 0 {
                self.q = q;
            } else {
                self.division = Some((due as u8 + 1, q));
            }
        }
        limit - left
    }

    /// Write back what a line of three or more cycles leaves in the
    /// pipeline.
    #[inline(always)]
    fn settle(&mut self, line: &Line) {
        for (seen, tail) in self.seen.iter_mut().zip(line.tail) {
            let tail = tail.map(|at| seen[usize::from(at & 63)]);
            seen[..3].copy_from_slice(&tail);
        }
        self.pending = line.writes;
        self.m_bit = line.interlock;
    }

    /// As `n` cycles in which nothing issues, while the flag pipe is in
    /// `seen`.
    #[inline(never)]
    fn wait(&mut self, n: u32, mac: u32) {
        let flags = [mac, self.flags.clip];
        for at in 0..3 {
            let from = at + n as usize;
            self.pending[at] = if from < 3 { self.pending[from] } else { 0 };
            for (seen, flags) in self.seen.iter_mut().zip(flags) {
                seen[at] = if from < 3 { seen[from] } else { flags };
            }
        }
    }
}

#[test]
fn consecutive_full_transfers_share_a_step_but_keep_both_issue_cycles() {
    let mut cache = Box::<super::Vu0Cache>::default();
    let mut v = super::Vu0::default();
    let code = v.code_mut().as_chunks_mut::<8>().0;
    const END: u64 = 0x400002ff_8000033c;
    let load = 0x000002ff_01e10fffu64; // LQ vf1, -1(vi1)
    let store = 0x000002ff_03e10800u64; // SQ vf1, 0(vi1)
    code[2] = END.to_le_bytes();
    for (first, second, steps) in [
        (load, load, 1),
        (store, store, 1),
        (load, store, 2),
        (store, load, 2),
        (load, load & !(1 << 21), 2),
        (store & !(1 << 21), store, 2),
        (load, load & !(1 << 16), 2), // VF0 discards the loaded value.
    ] {
        code[0] = first.to_le_bytes();
        code[1] = second.to_le_bytes();
        cache.trace(0, code);
        let line = cache.lines[0];
        assert_eq!(line.pairs, 2);
        assert_eq!(line.steps, steps, "{first:x} {second:x}");
        if steps == 1 {
            assert_eq!(line.cycles, 2);
        }
    }
}
