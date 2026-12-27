//! Random programs in bursts against `Cpu::step`, on a bus that uses the
//! whole contract: guarded data, registers and interrupt lines that change
//! with time, a VU0 that runs programs, code that other devices replace, and
//! pages with several addresses.
use crate::steps::{End, run};
use crate::vu::{launches, tests::Random, tests::pair as pair_of_vu0};
use crate::{Cpu, EeBus, Step, Vu0, WaitLoop};
use alloc::{boxed::Box, vec, vec::Vec};
use emu_common::state::{State, Stream};

/// Four pages that mostly hold code, four with data, and the scratchpad.
const CODE: u32 = 0x4000;
const RAM: u32 = 0x8000;
const SCRATCH: u32 = 0x70000000;
const REGISTER: u32 = 0x10000000;
/// Where the TLB shows the RAM.
const MAPPED: u32 = 0x400000;

#[derive(Default)]
struct Bus {
    memory: Vec<u8>,
    /// Start and size of what a device has yet to read or, with the flag,
    /// to write.
    guards: Vec<(u32, u32, bool)>,
    now: u32,
    until: u32,
    vu0: Box<Vu0>,
    /// Cycles until something may start VU0.
    window: u32,
    /// Cycles of the burst that VU0 has behind it.
    done: u32,
    kernel: bool,
    /// Interrupt lines that the burst does not watch, and when they rise.
    hidden: (u32, u32),
}
impl Bus {
    /// Let VU0 run for some cycles. An error only stops it.
    fn clock(&mut self, n: u32) {
        for _ in 0..n {
            if self.vu0.running && self.vu0.step_scalar().is_err() {
                self.vu0.running = false;
            }
        }
    }
    fn condition(&self, elapsed: u32) -> bool {
        ((self.now + elapsed) / 97) & 1 != 0
    }
    fn copy(&mut self) -> Self {
        let mut vu0 = Box::<Vu0>::default();
        vu0.state(&mut Stream::Read(&self.vu0.image())).unwrap();
        Self {
            memory: self.memory.clone(),
            guards: self.guards.clone(),
            vu0,
            ..*self
        }
    }
    fn same(&mut self, other: &mut Self) -> bool {
        self.memory == other.memory && self.vu0.image() == other.vu0.image()
    }
    fn at(a: u32) -> Option<usize> {
        match a {
            0..RAM => Some(a as usize),
            SCRATCH..0x70004000 => Some((a - SCRATCH + RAM) as usize),
            _ => None,
        }
    }
    fn word(&self, a: u32) -> Option<u32> {
        Some(u32::from_le_bytes(
            *self.memory[Self::at(a)?..].first_chunk()?,
        ))
    }
    fn put(&mut self, a: u32, w: u32) {
        self.memory[Self::at(a).unwrap()..][..4].copy_from_slice(&w.to_le_bytes());
    }
    fn free(&self, a: u32, n: usize, store: bool) -> bool {
        Self::at(a).is_some()
            && !self.guards.iter().any(|&(start, bytes, written)| {
                (store || written) && a < start + bytes && start < a + n as u32
            })
    }
    /// The register counts the periods of a clock.
    fn register(&self, elapsed: u32) -> Option<u32> {
        let value = self.now / 61;
        (value == (self.now + elapsed) / 61).then_some(value)
    }
}
impl EeBus for Bus {
    fn local_page(&mut self, base: usize) -> Option<&mut [u8; 4096]> {
        self.memory[Self::at(base as u32)?..].first_chunk_mut()
    }
    fn guards(&self) -> [u64; 2] {
        let mut pages = [0; 2];
        for &(start, _, written) in &self.guards {
            let bit = WaitLoop::page_bit(start);
            pages[1] |= bit;
            if written {
                pages[0] |= bit;
            }
        }
        pages
    }
    fn load(&mut self, a: u32, n: usize) -> Option<u128> {
        if a == REGISTER && n == 4 {
            return self.register(0).map(u128::from);
        }
        let mut bytes = [0; 16];
        bytes[..n].copy_from_slice(&self.memory[Self::at(a)?..][..n]);
        Some(u128::from_le_bytes(bytes))
    }
    fn store(&mut self, a: u32, n: usize, v: u128) -> bool {
        let Some(at) = Self::at(a) else { return false };
        self.memory[at..][..n].copy_from_slice(&v.to_le_bytes()[..n]);
        true
    }
    fn plain(&self, a: u32) -> Option<u32> {
        self.word(a)
    }
    fn local_ram(&self, a: u32, n: usize) -> bool {
        self.free(a, n, false)
    }
    fn local_store(&self, a: u32, n: usize) -> bool {
        self.free(a, n, true)
    }
    fn fetch_page(&self, a: u32) -> bool {
        self.free(a & !4095, 4096, false)
    }
    fn poll_word(&self, a: u32) -> Option<u32> {
        if a == REGISTER {
            self.register(self.until - self.now - 1)
        } else {
            self.word(a).filter(|_| self.free(a, 4, false))
        }
    }
    fn burst_word(&self, a: u32, elapsed: u32) -> Option<u32> {
        (a == REGISTER).then(|| self.register(elapsed))?
    }
    fn vu0(&mut self) -> Option<&mut Vu0> {
        Some(&mut self.vu0)
    }
    fn vu0_window(&self) -> u32 {
        self.window
    }
    fn vu0_at(&mut self, elapsed: u32, launch: bool) -> Option<&mut Vu0> {
        if !self.vu0.running && !launch {
            return (elapsed < self.window).then_some(&mut self.vu0);
        }
        if self.window != u32::MAX {
            return None;
        }
        self.clock(elapsed - self.done);
        self.done = elapsed;
        Some(&mut self.vu0)
    }
    fn vu0_wait(&mut self, w: u32, limit: u32) -> u32 {
        let mut n = 0;
        while n < limit && self.vu0.interlocked(w) {
            self.clock(1);
            n += 1;
        }
        self.done += n;
        n
    }
    fn condition(&self) -> bool {
        self.condition(0)
    }
    fn kernel(&self) -> bool {
        self.kernel
    }
    fn unseen(&self, elapsed: u32) -> u32 {
        let (lines, at) = self.hidden;
        let lines = if self.now + elapsed < at { 0 } else { lines };
        lines | u32::from(self.condition(elapsed) != self.condition(0)) << 2
    }
}

// Registers 1 to 7 hold values, 8 to 15 addresses of data, 16 to 19
// addresses of code, 20 to 23 values for Status, and 24 one for PCCR.
const VALUES: u32 = 8;
const ERET: u32 = 0x42000018;
fn mfc0(t: u32, d: u32) -> u32 {
    0x40000000 | t << 16 | d << 11
}
fn mtc0(t: u32, d: u32) -> u32 {
    0x40800000 | t << 16 | d << 11
}
fn instruction(random: &mut Random) -> u32 {
    let [s, t, d] = core::array::from_fn(|_| random.below(VALUES));
    let regs = s << 21 | t << 16;
    let data = (8 + random.below(8)) << 21 | t << 16;
    let imm = random.next() & 65535;
    let near = random.below(24).wrapping_sub(14) & 65535;
    match random.below(48) {
        0..=2 => 0,
        3..=9 => random.one(&[8, 9, 9, 10, 11, 12, 13, 14, 15, 24, 25]) << 26 | regs | imm,
        10..=17 => {
            let f = random.one(&[
                0, 2, 3, 4, 6, 7, 10, 11, 15, 16, 17, 18, 19, 20, 22, 23, 24, 25, 26, 27, 32, 33,
                34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 54, 56,
                58, 59, 60, 62, 63,
            ]);
            regs | d << 11 | random.below(32) << 6 | f
        }
        18..=20 => {
            let op = random.one(&[30, 32, 33, 35, 35, 36, 37, 39, 49, 55]);
            op << 26 | data | random.below(64) << 4
        }
        21..=23 => {
            let op = random.one(&[31, 40, 41, 43, 43, 57, 63]);
            op << 26 | data | random.below(64) << 4
        }
        24 => {
            let op = random.one(&[26, 27, 34, 38, 42, 44, 45, 46]);
            op << 26 | data | random.below(1024)
        }
        // Any alignment, and addresses without memory.
        25 => random.one(&[30, 31, 33, 35, 37, 39, 41, 43, 49, 55, 57, 63]) << 26 | data | imm,
        26..=29 => random.one(&[4, 5, 6, 7, 20, 21, 22, 23]) << 26 | regs | near,
        30 => {
            let rt = random.one(&[0, 1, 2, 3, 16, 17, 18, 19, 24, 25, 8, 9, 10, 11, 12, 14]);
            1 << 26 | s << 21 | rt << 16 | near
        }
        31 => {
            let page = random.one(&[0, MAPPED]);
            random.one(&[2, 3]) << 26 | (page + random.below(CODE)) >> 2
        }
        32 => {
            let rs = 16 + random.below(4);
            let rd = random.one(&[d, d, d, rs]);
            rs << 21 | rd << 11 | 8 | random.below(2)
        }
        33 | 34 => {
            let f = random.one(&[0, 1, 2, 3, 4, 5, 6, 7, 24, 28, 32, 36, 48, 50, 52, 54]);
            0x46000000 | t << 16 | s << 11 | d << 6 | f
        }
        35 => {
            let rs = random.one(&[0, 2, 4, 6, 8, 8]);
            let low = if rs == 8 {
                near
            } else {
                (random.below(2) * 31) << 11 | s << 11
            };
            17 << 26 | rs << 21 | t << 16 | low
        }
        36 => 28 << 26 | regs | d << 11 | random.below(2048),
        37 => mfc0(t, random.one(&[8, 9, 9, 10, 12, 13, 13, 14, 25])),
        // VU0: transfers, macro instructions and memory.
        38..=40 => {
            let rs = 16 + random.below(16);
            let f = random.next() & 0x7ff;
            18 << 26 | rs << 21 | t << 16 | s << 11 | f
        }
        41 | 42 => {
            let rs = random.one(&[1, 2, 5, 6]);
            18 << 26 | rs << 21 | t << 16 | random.below(32) << 11 | random.below(2)
        }
        43 => random.one(&[54, 62]) << 26 | data | random.below(64) << 4,
        44 | 45 => {
            let timer = random.one(&[9, 10, 11, 13]);
            let pc = random.one(&[14, 14, 30]);
            let counter = 25 << 11 | random.one(&[1, 3]);
            let from = random.below(4);
            random.one(&[
                0x42000038,
                0x42000039,
                ERET,
                0x42000001, // TLBR, TLBWI, TLBWR and TLBP
                0x42000002,
                0x42000006,
                0x42000008,
                0xbc000000,
                0xcc000000,
                0x0000000c,
                0x0000000d,
                mtc0(t, timer),
                mtc0(20 + from, 12),
                mtc0(16 + from, pc),
                mtc0(24, 25),
                mfc0(t, 0) | counter,
                mtc0(t, 0) | counter,
                0x41000000 | from << 16 | near,
            ])
        }
        46 => {
            // Start VU0 at an address in the instruction or in CMSAR0.
            let f = random.one(&[0x38, 0x38, 0x39]);
            0x4a000000 | random.below(512) << 6 | f
        }
        _ => random.next(),
    }
}

/// A loop that waits, or almost does.
fn wait(random: &mut Random) -> Vec<u32> {
    let t = 1 + random.below(VALUES - 1);
    let base = 8 + random.below(8);
    let mut code = vec![];
    let mut back = 0;
    match random.below(6) {
        0 => code.extend([0, 0x42000038, 0][..random.below(4) as usize].iter()),
        1 => {
            let s = random.one(&[t, t, t, 1]);
            code.push(0x2400ffff | s << 21 | t << 16)
        }
        2 => {
            // The integer registers look the same after each round.
            let rt = t << 16;
            let address = base << 21 | rt | random.below(64) << 4;
            let (get, put) = random.one(&[
                (35 << 26 | address, 43 << 26 | address),
                (t << 11 | 16, t << 21 | 17),
                (t << 11 | 18, t << 21 | 19),
                (t << 11 | 40, t << 21 | 41),
                (28 << 26 | t << 11 | 16, 28 << 26 | t << 21 | 17),
                (17 << 26 | rt, 17 << 26 | 4 << 21 | rt),
                (0x48220000 | rt, 0x48a20000 | rt),
            ]);
            code.extend([get, 0x24000001 | t << 21 | rt, put, 0x24000001 | rt]);
        }
        3 => code.push(random.one(&[
            0x46010800,                     // ADD.S f0,f1,f1
            0x46010000,                     // ADD.S f0,f0,f1
            0x46010018,                     // ADDA.S f0,f1
            0x4be20868,                     // VADD vf1,vf1,vf2
            0x4be208bc,                     // VADDAx acc,vf1,vf2x
            0x70000000 | t << 21 | t << 16, // MADD
            0x70000020 | t << 21 | t << 16, // MADD1
        ])),
        _ => {
            if random.below(3) == 0 {
                // The low half of the address again.
                code.push(13 << 26 | base << 21 | base << 16);
                back = random.below(2);
            }
            code.push(35 << 26 | base << 21 | t << 16 | random.below(4) << 2);
            if random.below(2) == 0 {
                code.push(12 << 26 | t << 21 | t << 16 | 1 << random.below(6));
            }
            code.resize(code.len() + random.below(4) as usize, 0);
            back ^= random.below(8) / 7;
        }
    }
    let distance = (back as i32 - code.len() as i32 - 1) as u32 & 65535;
    code.push(match code.first() {
        Some(w) if *w != 0 && *w >> 26 != 16 => random.one(&[4, 5]) << 26 | t << 21 | distance,
        _ => 0x10000000 | distance,
    });
    code.push(if random.below(4) == 0 {
        0x24000000 | t << 16 | random.below(9)
    } else {
        0
    });
    if random.below(3) == 0 {
        let at = random.below(code.len() as u32) as usize;
        code[at] = if random.below(2) == 0 {
            code[at] ^ 1 << random.below(32)
        } else {
            instruction(random)
        };
    }
    code
}

/// A few instructions that belong together.
fn sequence(random: &mut Random) -> Vec<u32> {
    let t = 1 + random.below(VALUES - 1);
    let (first, last) = match random.below(6) {
        // Arm Compare.
        0 => {
            let next = 0x24000000 | t << 21 | t << 16 | random.below(90);
            return vec![mfc0(t, 9), next, mtc0(t, 11)];
        }
        1 => (0x42000039, 0x42000038),
        2 => (mtc0(20 + random.below(4), 12), 0x0000000c),
        3 => (0x0000000c, mfc0(t, 9)),
        // Start VU0 and wait for it, or for an M bit.
        4 => {
            let rs = random.one(&[1, 2, 5, 6]);
            let wait = 0x48000001 | rs << 21 | t << 16 | random.below(32) << 11;
            (0x4a000038 | random.below(512) << 6, wait)
        }
        _ => (0x4a000038 | random.below(512) << 6, 0x4be208e8),
    };
    let mut code = vec![first];
    for _ in 0..random.below(8) {
        code.push(instruction(random));
    }
    code.push(last);
    code
}

/// What an exception runs. Behind SYSCALL and the like it goes on.
fn handler(random: &mut Random, trap: bool) -> Vec<u32> {
    let t = 1 + random.below(VALUES - 1);
    let mut code = vec![];
    for _ in 0..random.below(4) {
        code.push(instruction(random));
    }
    code.push(mfc0(t, 13));
    if trap {
        code.extend([mfc0(t, 14), 0x24000004 | t << 21 | t << 16, mtc0(t, 14)]);
    }
    for _ in 0..random.below(4) {
        code.push(instruction(random));
    }
    code.push(ERET);
    code
}

/// Both sides of the comparison.
struct Pair {
    slow: (Cpu, Bus),
    fast: (Cpu, Bus),
}
impl Pair {
    fn both(&mut self, f: impl Fn(&mut Cpu, &mut Bus)) {
        f(&mut self.slow.0, &mut self.slow.1);
        f(&mut self.fast.0, &mut self.fast.1);
    }
    /// New registers and a new place to run, often in front of a loop.
    fn restart(&mut self, random: &mut Random, loops: &[u32]) {
        let mut gpr = [0u128; 32];
        for r in &mut gpr[1..] {
            *r = (0..4).fold(0, |v, _| v << 32 | u128::from(random.next()));
        }
        let small = |v: u32| u128::from(v as i32 as u64);
        for r in &mut gpr[1..VALUES as usize] {
            match random.below(4) {
                0 => *r = small(random.below(80)),
                1 => *r = small(random.below(9).wrapping_neg()),
                // Stored into the code, it does something.
                2 => *r = small(instruction(random)),
                _ => (),
            }
        }
        let bases = [0x80000000, 0xa0000000, MAPPED, 0, 0x20000000];
        let base = |random: &mut Random| random.one(&bases);
        for r in &mut gpr[8..16] {
            let (from, len) = random.one(&[(CODE, RAM - CODE), (CODE, 4096), (0, CODE)]);
            *r = small(base(random) + from + random.below(len / 16) * 16);
        }
        gpr[8] = small(SCRATCH + random.below(960) * 16);
        gpr[9] = small(0xb0000000);
        gpr[10] = small(0xb0000000);
        // Mostly the end of a page or the place of the last start.
        let pc = base(random) + random.below(4) * 4096 + random.one(&[0x180, 0x800, 4040]);
        let pc = match random.below(3) {
            0 if !loops.is_empty() => base(random) + random.one(loops),
            _ => pc + random.below(14) * 4,
        };
        for r in &mut gpr[16..18] {
            *r = small((pc & !4095) + random.below(1024) * 4);
        }
        for r in &mut gpr[18..20] {
            *r = small(base(random) + random.below(CODE / 4) * 4);
        }
        gpr[16] |= u128::from(random.below(4) / 3) * 2;
        let status = |random: &mut Random| {
            let on = random.one(&[0, 1, 0x10000, 0x10001, 0x10001, 0x10001]);
            let level = random.one(&[0, 0, 0, 0, 0, 2, 4]);
            let user = random.one(&[0, 0, 0, 8, 16]);
            0x70000000 | on | level | user | random.next() & 0x8c00
        };
        for r in &mut gpr[20..24] {
            *r = small(status(random));
        }
        // Count cycles, each in some modes.
        gpr[24] = small(random.next() & 0x8000781e | 0x8020);
        let float: [u32; 32] = core::array::from_fn(|_| random.number());
        let mode = status(random);
        let direct = random.below(6) == 0;
        self.both(|cpu, _| {
            cpu.gpr = gpr;
            cpu.fpr = float;
            cpu.pc = pc;
            cpu.next_pc = pc + 4;
            cpu.delay = false;
            cpu.cop0.regs[12] = mode;
            cpu.cop0.regs[14] = pc;
            cpu.cop0.regs[30] = pc;
            cpu.cop0.direct = direct;
        });
    }
    /// Where an instruction a little further on finds its data.
    fn data(&self, random: &mut Random) -> Option<u32> {
        let (cpu, bus) = &self.fast;
        let pc = cpu.cop0.translate(cpu.pc, false).ok()?;
        let w = bus.word(pc.wrapping_add(4 * random.below(40)))?;
        let base = (w >> 21 & 31) as usize;
        if w >> 26 < 26 || !(8..16).contains(&base) {
            return None;
        }
        let a = (cpu.gpr[base] as u32).wrapping_add(w as i16 as u32);
        let a = cpu.cop0.translate(a, false).ok()?;
        (a < RAM).then_some(a & !15)
    }
    /// Another TLB entry for the RAM, or another ASID.
    fn remap(&mut self, random: &mut Random) {
        let index = random.below(5);
        let page = |random: &mut Random| {
            // Mostly valid, often writable, sometimes for every ASID.
            let flags = random.one(&[0, 2, 2, 6, 6, 6, 7, 3]);
            random.below(8) << 6 | flags
        };
        let lo = [page(random), page(random)];
        let asid = random.below(3);
        let hi = MAPPED + random.below(4) * 8192 + random.below(3);
        let replace = random.below(2) == 0;
        self.both(|cpu, _| {
            if replace {
                let regs = &mut cpu.cop0.regs;
                (regs[0], regs[5], regs[10]) = (index, 0, hi);
                [regs[2], regs[3]] = lo;
                cpu.cop0.control(2).unwrap();
            }
            cpu.cop0.regs[10] = asid;
        });
    }
}

fn programs(seed: u32, rounds: u32) {
    let mut random = Random(seed);
    let side = || {
        let bus = Bus {
            memory: vec![0; RAM as usize + 0x4000],
            ..Bus::default()
        };
        (Cpu::new(0), bus)
    };
    let mut pair = Pair {
        slow: side(),
        fast: side(),
    };
    pair.both(|cpu, _| {
        let regs = &mut cpu.cop0.regs;
        (regs[0], regs[5], regs[10]) = (47, 0, SCRATCH);
        (regs[2], regs[3]) = (0x80000007, 7);
        cpu.cop0.control(2).unwrap();
    });
    let (mut plain, mut scalar, mut skipped) = (0, 0, 0);
    let (mut traps, mut interrupts, mut starts, mut stalls) = (0, 0, 0, 0);
    for _ in 0..rounds {
        // New code under a warm cache. The memory carries over.
        let mut loops = vec![];
        for page in 0..CODE / 4096 {
            let mut at = 0;
            while at < 1024 {
                let code = match random.below(24) {
                    0 | 1 => {
                        loops.push(4096 * page + 4 * at);
                        wait(&mut random)
                    }
                    2 => sequence(&mut random),
                    _ => vec![instruction(&mut random)],
                };
                for w in code.into_iter().take(1024 - at as usize) {
                    pair.both(|_, bus| bus.put(4096 * page + 4 * at, w));
                    at += 1;
                }
            }
        }
        for (at, trap) in [(0x180, true), (0x200, false)] {
            for (n, w) in handler(&mut random, trap).into_iter().enumerate() {
                pair.both(|_, bus| bus.put(at + 4 * n as u32, w));
            }
        }
        for n in 0..512 {
            let end = u64::from(random.below(12) == 0) << 62;
            let code = (pair_of_vu0(&mut random) | end).to_le_bytes();
            pair.both(|_, bus| bus.vu0.code_mut()[8 * n..][..8].copy_from_slice(&code));
        }
        for run in 0..150 {
            if run % 10 == 0 {
                pair.restart(&mut random, &loops);
                let kernel = random.below(5) != 0;
                pair.both(|_, bus| bus.kernel = kernel);
            }
            if random.below(6) == 0 {
                pair.remap(&mut random);
            }
            if random.below(6) == 0 {
                let (compare, mask) = (random.below(300), random.next() & 0x18401);
                let lines = random.below(4);
                pair.both(|cpu, _| {
                    cpu.cop0.regs[11] = cpu.cop0.regs[9].wrapping_add(compare);
                    cpu.cop0.regs[12] = cpu.cop0.regs[12] & !0x18401 | mask;
                    cpu.irq(lines & 1 != 0, lines & 2 != 0);
                });
            }
            if random.below(8) == 0 {
                // Somebody else stops VU0.
                pair.both(|_, bus| bus.vu0.running = false);
            }
            if random.below(6) == 0 {
                // Somebody else replaces an instruction.
                let at = random.below(CODE / 4) * 4;
                let near = pair.slow.0.pc & (CODE - 1) & !3;
                let at = if random.below(4) == 0 {
                    at
                } else {
                    (near + at % 128) % CODE
                };
                let w = instruction(&mut random);
                pair.both(|_, bus| bus.put(at, w));
            }

            let mut budget = random.one(&[1, 1, 2, 3, 5, 9, 33, 70, 250, 700]);
            let near: [_; 8] = core::array::from_fn(|_| pair.data(&mut random));
            let mut near = near.into_iter().flatten();
            let (cpu, bus) = &mut pair.fast;
            // Interrupt lines may rise on their own. The bus ends a burst
            // there if they are enabled when it starts.
            let high = cpu.cop0.regs[13] >> 10 & 3;
            let low = (random.below(8) / 4 * random.below(4)) & !high;
            let watched = low & cpu.cop0.enabled_lines();
            let at = 1 + random.below(50);
            if watched != 0 {
                budget = budget.min(at);
            }
            let rise = |cpu: &mut Cpu| {
                let lines = high | low;
                cpu.irq(lines & 1 != 0, lines & 2 != 0);
            };
            bus.hidden = (low & !watched, bus.now + at);
            bus.until = bus.now + budget;
            bus.window = random.one(&[u32::MAX, u32::MAX, u32::MAX, 0, budget / 2]);
            let written = random.below(2) == 0;
            for _ in 0..random.below(6).saturating_sub(3) {
                let any = random.below(RAM / 16) * 16;
                let start = near.next().unwrap_or(any);
                let bytes = (16 << random.below(5)).min(4096 - start % 4096);
                bus.guards.push((start, bytes, written));
            }
            // What a device is about to write does not count yet, and what
            // it is about to read must stay.
            let before = bus.memory.clone();
            for &(start, bytes, _) in bus.guards.iter().filter(|g| g.2) {
                for n in start..start + bytes {
                    bus.memory[n as usize] = before[n as usize] ^ 0x55;
                }
            }
            let guarded = bus.memory.clone();
            let mut observed = (cpu.clone(), bus.copy());
            let mut visits = vec![];
            let n = cpu.run_plain_until_scalar(bus, budget);
            let (other, copy) = &mut observed;
            let visit = |a, w| visits.push((a, w));
            assert_eq!(other.run_observed(copy, budget, visit), n);
            assert!(other == cpu && copy.same(bus));
            assert!(n <= budget);
            let range = |guard: &(u32, u32, bool)| {
                let start = guard.0 as usize;
                start..start + guard.1 as usize
            };
            for guard in bus.guards.iter().map(range) {
                assert!(bus.memory[guard.clone()] == guarded[guard]);
            }
            for guard in bus.guards.drain(..) {
                let range = range(&guard);
                bus.memory[range.clone()].copy_from_slice(&before[range]);
            }

            bus.clock(n - bus.done);
            bus.done = 0;
            bus.now += n;
            if n >= at {
                rise(cpu);
            }

            let window = bus.window;
            let (cpu, bus) = &mut pair.slow;
            let mut trace = vec![];
            for i in 0..n {
                let fetched = (!cpu.cop0.pending()).then(|| {
                    let pc = cpu.cop0.translate(cpu.pc, false).unwrap();
                    (pc, bus.word(pc).unwrap())
                });
                if let Some((_, w)) = fetched
                    && matches!(w >> 26, 18 | 54 | 62)
                {
                    let start = w >> 25 == 0x25 && launches(w);
                    let idle = !start && !bus.vu0.running;
                    assert!(window == u32::MAX || i < window && idle, "{i} {w:x}");
                    starts += u32::from(start);
                }
                match (cpu.step(bus), fetched) {
                    (Step::Stalled, _) => stalls += 1,
                    (Step::Retired, Some(visit)) => trace.push(visit),
                    (Step::Exception(0), None) if bus.kernel => interrupts += 1,
                    (Step::Exception(8..=10 | 12 | 13), Some(visit)) if bus.kernel => {
                        trace.push(visit);
                        traps += 1;
                    }
                    other => panic!("{other:x?} before {:x}", cpu.pc),
                }
                bus.clock(1);
                bus.now += 1;
                if i + 1 == at {
                    rise(cpu);
                }
            }
            plain += n;
            if visits.len() < trace.len() {
                skipped += 1;
            } else {
                assert!(visits.len() - trace.len() <= 1);
                assert_eq!(visits[..trace.len()], trace);
            }
            assert!(pair.slow.0 == pair.fast.0, "after {n} of {budget}");
            assert!(pair.slow.1.same(&mut pair.fast.1));
            if n < budget {
                let slow = pair.slow.0.step(&mut pair.slow.1);
                assert_eq!(slow, pair.fast.0.step(&mut pair.fast.1));
                pair.both(|cpu, bus| {
                    bus.clock(1);
                    bus.now += 1;
                    if n + 1 == at {
                        rise(cpu);
                    }
                });
                scalar += 1;
            }
        }
    }
    // Both ways and everything that a burst can do have to be common.
    let counts = [
        plain / 20,
        scalar,
        skipped,
        traps,
        interrupts,
        starts,
        stalls,
    ];
    assert!(plain > 20 * scalar, "{plain} {scalar}");
    assert!(counts.iter().all(|&n| n > 2 * rounds), "{counts:?}");
}

#[test]
fn random_programs_match_the_reference() {
    programs(1, 300);
}

#[test]
fn a_misaligned_target_ends_the_chain() {
    let mut bus = Bus {
        memory: vec![0; RAM as usize + 0x4000],
        ..Bus::default()
    };
    // JR r1, and nothing but NOPs behind it.
    bus.put(0, 1 << 21 | 8);
    for low in 1..4 {
        let mut cpu = Cpu::new(0x80000000);
        cpu.write(1, 0x80000010 | low);
        assert_eq!(cpu.run_plain_until_scalar(&mut bus, 20), 2);
        assert_eq!(cpu.pc, 0x80000010 | low as u32);
        assert_eq!(cpu.step(&mut bus), Step::Exception(4));
    }
}

#[test]
fn an_empty_translation_matches_no_unaligned_address() {
    for op in [30, 31, 33, 35, 37, 39, 41, 43, 49, 54, 55, 57, 62, 63] {
        // Page 0 with ASID 0 is what a cleared entry could stand for.
        for address in 0..16 {
            let mut bus = Bus {
                memory: vec![0; RAM as usize + 0x4000],
                window: u32::MAX,
                ..Bus::default()
            };
            bus.put(CODE, op << 26 | 2 << 16 | address);
            let mut fast = Cpu::new(0x80000000 | CODE);
            fast.cop0.direct = true;
            fast.cop0.regs[12] = 0x70010000;
            let retired = fast.clone().step(&mut bus) == Step::Retired;
            assert_eq!(
                fast.run_plain_until_scalar(&mut bus, 1),
                u32::from(retired),
                "{op} {address}"
            );
        }
    }
}

/// Whatever `Cpu::step` retires has to run in a chain as well, apart from
/// what needs the scheduler. A missing one would only be slow.
#[test]
fn chains_take_every_plain_instruction() {
    let word = |op: u32, rs: u32, rt: u32, low: u32| op << 26 | rs << 21 | rt << 16 | low;
    let mut words: Vec<u32> = (0..64).map(|op| word(op, 1, 2, 0)).collect();
    for i in 0..64 {
        words.push(word(0, 1, 2, 3 << 11 | 4 << 6 | i));
        words.push(word(1, 1, i & 31, 0));
        for k in 0..32 {
            words.push(word(28, 1, 2, 3 << 11 | k << 6 | i));
            words.push(word(16, i >> 5 << 4, 2, k << 11));
            words.push(word(16, 16, 0, i));
            words.push(word(17, k, 2, 3 << 11 | i));
            words.push(word(17, i >> 1, 2, k << 11));
            words.push(word(18, i >> 1, 2, k << 11));
            words.push(word(18, 31, 2, 3 << 11 | k << 6 | i));
        }
    }
    const PC: u32 = 0x80000000;
    let mut bus = Bus {
        memory: vec![0; RAM as usize + 0x4000],
        window: u32::MAX,
        ..Bus::default()
    };
    let mut first = Cpu::new(PC);
    first.gpr[1] = (PC + CODE) as i32 as u64 as u128;
    first.gpr[2] = 5;
    first.cop0.regs[12] = 0x70010000;
    first.cop0.space();
    for store in [false, true] {
        first.cop0.cached(PC + CODE, store).unwrap();
    }
    first.cop0.pages.guards = [0; 2];
    let (mut chained, mut alone) = (0, vec![]);
    for w in words {
        let (mut slow, mut fast) = (first.clone(), first.clone());
        bus.put(0, w);
        bus.vu0.running = false;
        if slow.step(&mut bus) != Step::Retired {
            continue;
        }
        bus.vu0.running = false;
        match run(&mut fast, &mut bus, w, PC, PC + 4, PC.wrapping_neg()) {
            End::Stop => chained += 1,
            end => alone.push((w, end)),
        }
    }
    // COP0 with other effects or a changing value, FBRST, VPU_STAT, branches
    // on VU1, CMSAR1, the two VU0 launches, and what is no macro instruction at all.
    alone.retain(|&(w, end)| {
        let (rs, rd, f) = (w >> 21 & 31, w >> 11 & 31, w & 63);
        let known = match w >> 26 {
            16 if rs == 0 => matches!(rd, 9 | 13 | 25),
            16 => matches!(f, 1 | 2 | 6 | 8 | 0x18 | 0x39),
            18 if rs < 16 => {
                rs == 8 || rs == 2 && rd == 29 || matches!(rs, 2 | 6) && matches!(rd, 28 | 31)
            }
            18 if launches(w) => return end != End::Ask,
            18 => w & 0x7ff == 0x2bf,
            _ => false,
        };
        !known || end != End::Alone
    });
    assert!(alone.is_empty() && chained > 5000, "{alone:x?} {chained}");
}

#[test]
fn straight_code_stops_before_a_page_that_dma_can_replace() {
    let mut bus = Bus {
        memory: vec![0; RAM as usize],
        guards: vec![(4096, 16, true)],
        ..Bus::default()
    };
    // Four identical ADDIU instructions, two on each side of the boundary.
    for at in [4088, 4092, 4096, 4100] {
        bus.put(at, 0x24210001);
    }
    let mut cpu = Cpu::new(0x80000ff8);
    assert_eq!(cpu.run_plain_until_scalar(&mut bus, 4), 2);
    assert_eq!((cpu.pc, cpu.gpr[1]), (0x80001000, 2));
    bus.put(4096, 0x24210010);
    bus.guards.clear();
    assert_eq!(cpu.run_plain_until_scalar(&mut bus, 2), 2);
    assert_eq!(cpu.gpr[1], 19);
}
