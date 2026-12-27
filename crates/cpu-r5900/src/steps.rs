//! Chains of plain EE instructions. A step covers the common case of one.
//! Otherwise it has changed nothing, and either the careful path in
//! `burst.rs` or `Cpu::step` has to look at the instruction.
//!
//! Each step calls the next one last, which optimized builds turn into a
//! jump. The host then sees one taken branch for an instruction, and has
//! one place for each kind to predict what follows. Wherever these calls
//! nest, `CHAIN` bounds their depth.
use crate::execute::trap;
use crate::{Cpu, EeBus, Vu0, sx};

/// The most instructions in a chain.
pub(crate) const CHAIN: u32 = 256;

/// Why a chain has ended, with `Cpu::pc` at the next instruction. In front
/// of a delay slot, `Cpu::delay` and `Cpu::next_pc` are set as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum End {
    /// It got to `Pages::stop` or leads to another page.
    Stop,
    /// It got to the start of a loop that may do nothing but wait.
    Back,
    /// `Cpu::single` has to look at the instruction.
    Ask,
    /// It uses COP0, traps, or needs `Cpu::step` after the burst.
    Alone,
}

/// Runs an instruction and those behind it. It takes the word, its address,
/// the address at which straight code has to stop, and the distance from
/// virtual to physical addresses in this page.
type Link<B> = fn(&mut Cpu, &mut B, u32, u32, u32, u32) -> End;

struct Table<B>(core::marker::PhantomData<B>);
macro_rules! links {
    ($($n:literal)*) => { [$(
        link::<B, { $n }>, link::<B, { $n + 1 }>, link::<B, { $n + 2 }>, link::<B, { $n + 3 }>,
        link::<B, { $n + 4 }>, link::<B, { $n + 5 }>, link::<B, { $n + 6 }>, link::<B, { $n + 7 }>,
    )*] };
}
impl<B: EeBus> Table<B> {
    /// By the primary opcode, and then by the function of SPECIAL.
    const LINKS: [Link<B>; 128] = links![0 8 16 24 32 40 48 56 64 72 80 88 96 104 112 120];
    /// The operations behind a primary opcode, from FLOAT on.
    const MORE: [Link<B>; 448] = links![
        128 136 144 152 160 168 176 184
        192 200 208 216 224 232 240 248
        256 264 272 280 288 296 304 312 320 328 336 344 352 360 368 376
        384 392 400 408 416 424 432 440
        448 456 464 472 480 488 496 504 512 520 528 536 544 552 560 568
    ];
}
/// Single precision by its function.
const FLOAT: u16 = 128;
/// MMI by its function, and MMI0, MMI2, MMI1 and MMI3 by the second one.
const MULTIMEDIA: u16 = 192;
const PACKED: u16 = 256;
/// VU0 macro instructions by their function, and the last four of these by
/// the second one.
const MACRO: u16 = 384;
const MACRO2: u16 = 448;
/// The operation if there is more to an opcode.
#[inline(always)]
fn more(op: u16, w: u32) -> Option<u32> {
    let f = w & 63;
    let packed = f & 0b011110 == 0b001000;
    Some(match op {
        17 if s(w) == 16 => u32::from(FLOAT) + f,
        18 if s(w) >= 16 && f >= 60 => u32::from(MACRO2) + (w >> 4 & 0x7c | w & 3),
        18 if s(w) >= 16 => u32::from(MACRO) + f,
        28 if packed => u32::from(PACKED) + ((f >> 4 | f & 1) << 5 | w >> 6 & 31),
        28 => u32::from(MULTIMEDIA) + f,
        _ => return None,
    })
}
#[inline(always)]
pub(crate) fn run<B: EeBus>(
    cpu: &mut Cpu,
    bus: &mut B,
    w: u32,
    pc: u32,
    stop: u32,
    offset: u32,
) -> End {
    let op = w >> 26;
    let at = if op == 0 { 64 | w & 63 } else { op };
    let links = &Table::<B>::LINKS;
    links[at as usize & 127](cpu, bus, w, pc, stop, offset)
}

/// What comes after an instruction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Next,
    /// The delay slot, and then the target.
    Taken(u32),
    /// The delay slot, and then the instruction behind it.
    Passed,
    /// The instruction behind the delay slot.
    Annulled,
    Ask,
    Alone,
}
use Flow::*;

fn link<B: EeBus, const OP: u16>(
    cpu: &mut Cpu,
    bus: &mut B,
    w: u32,
    pc: u32,
    stop: u32,
    offset: u32,
) -> End {
    if let Some(op) = more(OP, w) {
        let links = &Table::<B>::MORE;
        let at = (op - u32::from(FLOAT)) as usize;
        return links[at.min(447)](cpu, bus, w, pc, stop, offset);
    }
    let slot = pc.wrapping_add(4);
    let target = match step::<B, OP>(cpu, bus, w, pc) {
        Next => return next(cpu, bus, pc, stop, offset),
        Ask => return leave(cpu, pc, End::Ask),
        Alone => return leave(cpu, pc, End::Alone),
        Annulled => {
            let left = stop.wrapping_sub(slot) / 4 + cpu.cop0.pages.rest;
            return jump_to(cpu, bus, pc, slot.wrapping_add(4), left, offset);
        }
        Taken(target) => Some(target),
        Passed => None,
    };
    let behind = target.unwrap_or(slot.wrapping_add(4));
    if slot == stop {
        cpu.delay = true;
        cpu.next_pc = behind;
        return leave(cpu, slot, End::Stop);
    }
    let w = bus.code(slot.wrapping_add(offset));
    if w != 0 {
        // Another branch leaves the chain if it sees this flag.
        cpu.delay = true;
        let end = run(cpu, bus, w, slot, slot.wrapping_add(4), offset);
        if end != End::Stop {
            cpu.next_pc = behind;
            return end;
        }
        cpu.delay = false;
    }
    if target.is_none() {
        return next(cpu, bus, slot, stop, offset);
    }
    let left = stop.wrapping_sub(slot) / 4 - 1 + cpu.cop0.pages.rest;
    jump_to(cpu, bus, slot, behind, left, offset)
}

/// Go on behind the instruction at `pc`.
#[inline(always)]
fn next<B: EeBus>(cpu: &mut Cpu, bus: &mut B, pc: u32, stop: u32, offset: u32) -> End {
    let pc = pc.wrapping_add(4);
    if pc == stop {
        return leave(cpu, pc, End::Stop);
    }
    let w = bus.code(pc.wrapping_add(offset));
    run(cpu, bus, w, pc, stop, offset)
}

/// Go on at `target`, with `left` instructions to run.
#[inline(always)]
fn jump_to<B: EeBus>(
    cpu: &mut Cpu,
    bus: &mut B,
    from: u32,
    target: u32,
    left: u32,
    offset: u32,
) -> End {
    let pages = &mut cpu.cop0.pages;
    let mut end = End::Stop;
    if target <= from {
        // Only a loop without other effects may do nothing but wait.
        if pages.impure == 0 {
            end = End::Back;
        }
        pages.stale |= pages.impure != 0;
        pages.impure = 0;
    }
    if end == End::Back || left == 0 || (target ^ from) & !4095 != 0 || target & 3 != 0 {
        (pages.stop, pages.rest) = (target, left);
        return leave(cpu, target, end);
    }
    let room = left.min(1024 - (target >> 2 & 1023));
    let stop = target.wrapping_add(4 * room);
    (pages.stop, pages.rest) = (stop, left - room);
    let w = bus.code(target.wrapping_add(offset));
    run(cpu, bus, w, target, stop, offset)
}

#[inline(always)]
fn leave(cpu: &mut Cpu, pc: u32, end: End) -> End {
    cpu.pc = pc;
    end
}

#[inline(always)]
fn step<B: EeBus, const OP: u16>(cpu: &mut Cpu, bus: &mut B, w: u32, pc: u32) -> Flow {
    match OP {
        1 => regimm(cpu, w, pc),
        2 | 3 => jump(cpu, w, pc, OP == 3),
        4..=7 | 20..=23 => branch(cpu, w, pc, OP),
        16 => system(cpu, w),
        17 => cop1(cpu, w, pc),
        18 => cop2(cpu, bus, w),
        26 | 27 | 34 | 38 | 42 | 44..=46 => merge(cpu, bus, w, OP),
        30 | 32 | 33 | 35..=37 | 39 | 49 | 54 | 55 => load(cpu, bus, w, OP),
        31 | 40 | 41 | 43 | 57 | 62 | 63 => store(cpu, bus, w, OP),
        47 | 51 | 79 => Next, // CACHE, PREF and SYNC
        72 | 73 => jump_register(cpu, w, pc, OP == 73),
        81 | 83 | 88..=91 | 105 | 112..=116 | 118 => special(cpu, w, OP),
        ..FLOAT => alu(cpu, w, OP),
        FLOAT..MULTIMEDIA => float(cpu, w, OP - FLOAT),
        MULTIMEDIA..PACKED => mmi(cpu, w, u32::from(OP - MULTIMEDIA), w >> 6 & 31),
        PACKED..MACRO => {
            let k = u32::from(OP - PACKED);
            mmi(cpu, w, k >> 6 << 5 | 8 | k >> 5 & 1, k & 31)
        }
        _ => macro_op(cpu, bus, w, OP - MACRO),
    }
}
pub(crate) const EI: u32 = 0x42000038;

fn s(w: u32) -> usize {
    (w >> 21 & 31) as usize
}
fn t(w: u32) -> usize {
    (w >> 16 & 31) as usize
}
fn d(w: u32) -> usize {
    (w >> 11 & 31) as usize
}
fn imm(w: u32) -> u32 {
    w as i16 as u32
}

impl Cpu {
    /// The low half of a register, which is all that most instructions use.
    #[inline(always)]
    fn low(&self, r: usize) -> u64 {
        self.gpr[r & 31] as u64
    }
    /// Replace it. Clearing register 0 each time is cheaper than a branch.
    #[inline(always)]
    fn set(&mut self, r: usize, value: u64) {
        let to = &mut self.gpr[r & 31];
        *to = *to & !0 << 64 | u128::from(value);
        self.gpr[0] = 0;
    }
    /// This changes more than the registers that `LoopState` compares.
    #[inline(always)]
    fn impure(&mut self, w: u32) {
        self.cop0.pages.impure = w;
    }
}

/// The primary opcode, or 64 and the function of SPECIAL. None if the
/// result does not fit and the instruction has to trap.
#[inline(always)]
fn integer(cpu: &Cpu, code: u16, w: u32) -> Option<u64> {
    let (a, b) = (cpu.low(s(w)), cpu.low(t(w)));
    let (x, y) = (a as u32, b as u32);
    let (imm, bits) = (imm(w), u64::from(w & 65535));
    let wide = imm as i32 as i64;
    let shift = w >> 6 & 31;
    Some(match code {
        8 => (x as i32).checked_add(imm as i32)? as u64,
        9 => sx(x.wrapping_add(imm)),
        10 => u64::from((a as i64) < wide),
        11 => u64::from(a < wide as u64),
        12 => a & bits,
        13 => a | bits,
        14 => a ^ bits,
        15 => sx(w << 16),
        24 => (a as i64).checked_add(wide)? as u64,
        25 => a.wrapping_add(wide as u64),
        64 => sx(y << shift),
        66 => sx(y >> shift),
        67 => (y as i32 >> shift) as u64,
        68 => sx(y.wrapping_shl(x)),
        70 => sx(y.wrapping_shr(x)),
        71 => (y as i32).wrapping_shr(x) as u64,
        74 => {
            if b == 0 {
                a
            } else {
                cpu.low(d(w))
            }
        }
        75 => {
            if b != 0 {
                a
            } else {
                cpu.low(d(w))
            }
        }
        80 => cpu.hi,
        82 => cpu.lo,
        84 => b.wrapping_shl(x),
        86 => b.wrapping_shr(x),
        87 => (b as i64).wrapping_shr(x) as u64,
        96 => (x as i32).checked_add(y as i32)? as u64,
        97 => sx(x.wrapping_add(y)),
        98 => (x as i32).checked_sub(y as i32)? as u64,
        99 => sx(x.wrapping_sub(y)),
        100 => a & b,
        101 => a | b,
        102 => a ^ b,
        103 => !(a | b),
        104 => u64::from(cpu.sa >> 3),
        106 => u64::from((a as i64) < b as i64),
        107 => u64::from(a < b),
        108 => (a as i64).checked_add(b as i64)? as u64,
        109 => a.wrapping_add(b),
        110 => (a as i64).checked_sub(b as i64)? as u64,
        111 => a.wrapping_sub(b),
        120 => b << shift,
        122 => b >> shift,
        123 => (b as i64 >> shift) as u64,
        124 => b << (shift + 32),
        126 => b >> (shift + 32),
        127 => (b as i64 >> (shift + 32)) as u64,
        _ => return None,
    })
}
#[inline(always)]
fn alu(cpu: &mut Cpu, w: u32, code: u16) -> Flow {
    let Some(value) = integer(cpu, code, w) else {
        return Alone;
    };
    cpu.set(if code < 64 { t(w) } else { d(w) }, value);
    Next
}
#[inline(always)]
fn special(cpu: &mut Cpu, w: u32, code: u16) -> Flow {
    let (a, b) = (cpu.low(s(w)), cpu.low(t(w)));
    match code {
        81 => cpu.hi = a,
        83 => cpu.lo = a,
        105 => cpu.sa = (a as u32 & 15) * 8,
        112.. => {
            if trap(u32::from(code & 7), a, b).is_err() {
                return Alone;
            }
        }
        _ => cpu.multiply(u32::from(code - 64), a as u32, b as u32, d(w), false),
    }
    Next
}

#[inline(always)]
fn go(cpu: &Cpu, taken: bool, likely: bool, w: u32, pc: u32) -> Flow {
    if cpu.delay {
        return Alone;
    }
    if taken {
        Taken(pc.wrapping_add(4).wrapping_add(imm(w) << 2))
    } else if likely {
        Annulled
    } else {
        Passed
    }
}
#[inline(always)]
fn branch(cpu: &Cpu, w: u32, pc: u32, op: u16) -> Flow {
    let (a, b) = (cpu.low(s(w)), cpu.low(t(w)));
    let taken = match op & 3 {
        0 => a == b,
        1 => a != b,
        2 => a as i64 <= 0,
        _ => a as i64 > 0,
    };
    go(cpu, taken, op >= 20, w, pc)
}
#[inline(always)]
fn regimm(cpu: &mut Cpu, w: u32, pc: u32) -> Flow {
    let code = t(w);
    let a = cpu.low(s(w));
    match code {
        0..=3 | 16..=19 => {
            let taken = ((a as i64) < 0) == (code & 1 == 0);
            let flow = go(cpu, taken, code & 2 != 0, w, pc);
            if code & 16 != 0 && flow != Alone {
                cpu.set(31, sx(pc.wrapping_add(8)));
            }
            return flow;
        }
        8..=12 | 14 => {
            if trap(code as u32 & 7, a, imm(w) as i32 as u64).is_err() {
                return Alone;
            }
        }
        24 => cpu.sa = ((a as u32 ^ w) & 15) * 8,
        25 => cpu.sa = ((a as u32 ^ w) & 7) * 16,
        _ => return Alone,
    }
    Next
}
#[inline(always)]
fn jump(cpu: &mut Cpu, w: u32, pc: u32, link: bool) -> Flow {
    if cpu.delay {
        return Alone;
    }
    if link {
        cpu.set(31, sx(pc.wrapping_add(8)));
    }
    Taken(pc.wrapping_add(4) & 0xf0000000 | w << 2 & 0x0fffffff)
}
#[inline(always)]
fn jump_register(cpu: &mut Cpu, w: u32, pc: u32, link: bool) -> Flow {
    if cpu.delay {
        return Alone;
    }
    let target = cpu.low(s(w)) as u32;
    if link {
        cpu.set(d(w), sx(pc.wrapping_add(8)));
    }
    Taken(target)
}

/// MFC0 of what does not change by itself, and EI without an effect.
#[inline(always)]
fn system(cpu: &mut Cpu, w: u32) -> Flow {
    if w == EI && cpu.cop0.regs[12] & 0x10000 != 0 {
        return Next;
    }
    if w >> 21 & 31 != 0 || w & 0x7ff != 0 || matches!(d(w), 9 | 13 | 25) {
        return Alone;
    }
    cpu.set(t(w), sx(cpu.cop0.read_reg(d(w))));
    Next
}
#[inline(always)]
fn cop1(cpu: &mut Cpu, w: u32, pc: u32) -> Flow {
    match s(w) {
        20 => {
            if cpu.floating(w).is_err() {
                return Alone;
            }
        }
        0 => cpu.set(t(w), sx(cpu.fpr[d(w)])),
        2 => cpu.set(t(w), sx(cpu.read_fcr(d(w)))),
        4 => cpu.fpr[d(w)] = cpu.low(t(w)) as u32,
        6 => cpu.write_fcr(d(w), cpu.low(t(w)) as u32),
        8 => {
            let taken = (cpu.fcsr >> 23 & 1) as usize == t(w) & 1;
            return go(cpu, taken, t(w) & 2 != 0, w, pc);
        }
        _ => return Alone,
    }
    cpu.impure(w);
    Next
}
#[inline(always)]
fn float(cpu: &mut Cpu, w: u32, op: u16) -> Flow {
    if cpu.float_op(w, op.into()).is_err() {
        return Alone;
    }
    cpu.impure(w);
    Next
}
/// VU0 while it is idle and nothing can start it.
#[inline(always)]
fn vu0<B: EeBus>(bus: &mut B) -> Option<&mut Vu0> {
    if bus.vu0_window() != u32::MAX {
        return None;
    }
    bus.vu0().filter(|vu| !vu.running)
}
/// COP2 instructions that need only VU0. FBRST controls both units.
/// VPU_STAT, the branch condition and CMSAR1 also depend on VU1.
pub(crate) fn unshared(w: u32) -> bool {
    match w >> 21 & 31 {
        2 => !matches!(w >> 11 & 31, 28 | 29 | 31),
        6 => !matches!(w >> 11 & 31, 28 | 31),
        1 | 5 | 16..=31 => true,
        _ => false,
    }
}
#[inline(always)]
fn cop2<B: EeBus>(cpu: &mut Cpu, bus: &mut B, w: u32) -> Flow {
    let Some(vu) = vu0(bus) else {
        return Ask;
    };
    if !unshared(w) || cpu.cop2(vu, 0, w).is_err() {
        return Alone;
    }
    cpu.gpr[0] = 0;
    cpu.impure(w);
    Next
}
#[inline(always)]
fn macro_op<B: EeBus>(cpu: &mut Cpu, bus: &mut B, w: u32, op: u16) -> Flow {
    // VCALLMS and VCALLMSR
    if matches!(op, 0x38 | 0x39) {
        return Ask;
    }
    let Some(vu) = vu0(bus) else {
        return Ask;
    };
    if !vu.macro_known(w, op.into()) {
        return Alone;
    }
    cpu.impure(w);
    Next
}
#[inline(always)]
fn mmi(cpu: &mut Cpu, w: u32, f: u32, k: u32) -> Flow {
    if cpu.mmi_op(w, f, k).is_err() {
        return Alone;
    }
    cpu.gpr[0] = 0;
    cpu.impure(w);
    Next
}

/// The page behind an address if nothing else needs a check. A guarded
/// page may hold data that a device has yet to move.
#[inline(always)]
fn local<'a, B: EeBus>(
    cpu: &Cpu,
    bus: &'a mut B,
    addr: u32,
    width: u32,
    store: bool,
) -> Option<&'a mut [u8; 4096]> {
    let pages = &cpu.cop0.pages;
    let store = usize::from(store);
    let (tag, page) = pages.entries[store][(addr >> 12) as usize % crate::PAGES];
    // The low bits of an unaligned address are not in any tag.
    if addr & (!4095 | (width - 1)) | pages.space != tag
        || pages.guards[store] >> (page & 63) & 1 != 0
    {
        return None;
    }
    bus.local_page((page & !4095) as usize)
}
#[inline(always)]
fn get<const N: usize>(page: &[u8; 4096], addr: u32) -> [u8; N] {
    let at = addr as usize & (4096 - N);
    *page[at..].first_chunk().unwrap()
}
#[inline(always)]
fn put<const N: usize>(page: &mut [u8; 4096], addr: u32, bytes: [u8; N]) {
    let at = addr as usize & (4096 - N);
    *page[at..].first_chunk_mut().unwrap() = bytes;
}
/// Bytes of a transfer, and the address with its low bits as they count.
#[inline(always)]
fn place(cpu: &Cpu, op: u16, w: u32) -> (u32, u32) {
    let addr = (cpu.low(s(w)) as u32).wrapping_add(imm(w));
    match op {
        30 | 31 => (addr & !15, 16),
        54 | 62 => (addr, 16),
        55 | 63 => (addr, 8),
        33 | 37 | 41 => (addr, 2),
        32 | 36 | 40 => (addr, 1),
        _ => (addr, 4),
    }
}
#[inline(always)]
fn load<B: EeBus>(cpu: &mut Cpu, bus: &mut B, w: u32, op: u16) -> Flow {
    let (addr, width) = place(cpu, op, w);
    let Some(page) = local(cpu, bus, addr, width, false) else {
        return Ask;
    };
    let value = match op {
        30 => {
            cpu.gpr[t(w)] = u128::from_le_bytes(get(page, addr));
            cpu.gpr[0] = 0;
            return Next;
        }
        49 => {
            cpu.fpr[t(w)] = u32::from_le_bytes(get(page, addr));
            cpu.impure(w);
            return Next;
        }
        54 => {
            let value = u128::from_le_bytes(get(page, addr));
            let Some(vu) = vu0(bus) else {
                return Ask;
            };
            vu.set_vector(t(w), value);
            cpu.impure(w);
            return Next;
        }
        55 => u64::from_le_bytes(get(page, addr)),
        35 => sx(u32::from_le_bytes(get(page, addr))),
        39 => u32::from_le_bytes(get(page, addr)).into(),
        33 => i16::from_le_bytes(get(page, addr)) as u64,
        37 => u16::from_le_bytes(get(page, addr)).into(),
        32 => i8::from_le_bytes(get(page, addr)) as u64,
        _ => u8::from_le_bytes(get(page, addr)).into(),
    };
    cpu.set(t(w), value);
    Next
}
#[inline(always)]
fn store<B: EeBus>(cpu: &mut Cpu, bus: &mut B, w: u32, op: u16) -> Flow {
    let (addr, width) = place(cpu, op, w);
    let vector = if op == 62 {
        let Some(vu) = vu0(bus) else {
            return Ask;
        };
        vu.vector(t(w))
    } else {
        0
    };
    let Some(page) = local(cpu, bus, addr, width, true) else {
        return Ask;
    };
    let value = cpu.low(t(w));
    match op {
        31 => put(page, addr, cpu.gpr[t(w)].to_le_bytes()),
        62 => put(page, addr, vector.to_le_bytes()),
        63 => put(page, addr, value.to_le_bytes()),
        43 => put(page, addr, (value as u32).to_le_bytes()),
        57 => put(page, addr, cpu.fpr[t(w)].to_le_bytes()),
        41 => put(page, addr, (value as u16).to_le_bytes()),
        _ => put(page, addr, [value as u8]),
    }
    cpu.impure(w);
    Next
}
#[inline(always)]
fn merge<B: EeBus>(cpu: &mut Cpu, bus: &mut B, w: u32, op: u16) -> Flow {
    let addr = (cpu.low(s(w)) as u32).wrapping_add(imm(w));
    let store = op >= 40;
    let Some(page) = local(cpu, bus, addr, 1, store) else {
        return Ask;
    };
    let (old, wide) = (cpu.low(t(w)), matches!(op, 26 | 27 | 44 | 45));
    let memory = if wide {
        u64::from_le_bytes(get(page, addr))
    } else {
        u32::from_le_bytes(get(page, addr)).into()
    };
    let value = merged(u32::from(op), addr, old, memory);
    if !store {
        cpu.set(t(w), value);
        return Next;
    }
    if wide {
        put(page, addr, value.to_le_bytes());
    } else {
        put(page, addr, (value as u32).to_le_bytes());
    }
    cpu.impure(w);
    Next
}
/// Left and right transfers merge the bytes on one side of an address with
/// a register or memory.
#[inline(always)]
pub(crate) fn merged(op: u32, addr: u32, register: u64, memory: u64) -> u64 {
    let (n, mask) = if matches!(op, 26 | 27 | 44 | 45) {
        (8, u64::MAX)
    } else {
        (4, 0xffffffff)
    };
    let left = matches!(op, 26 | 34 | 42 | 44);
    let offset = addr & (n - 1);
    let k = 8 * if left { n - 1 - offset } else { offset };
    let (b, m) = (register, memory);
    match (op < 40, left) {
        (true, true) => {
            let value = m << k | b & !(mask << k);
            if n == 4 { sx(value as u32) } else { value }
        }
        (true, false) => {
            let value = m >> k | b & !(mask >> k);
            // Only a complete LWR supplies the sign bit. A partial one
            // leaves every byte above the merge untouched.
            if n == 4 && k == 0 {
                sx(value as u32)
            } else {
                value
            }
        }
        (false, true) => m & !(mask >> k) | (b & mask) >> k,
        (false, false) => m & !(mask << k) | b << k,
    }
}
