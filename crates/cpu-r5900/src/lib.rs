//! Interpreter for the PS2 Emotion Engine. Bus transactions use physical
//! addresses, except for the dedicated 0x70000000 scratchpad aperture.
#![no_std]

mod decode;
use decode::Pipeline;
pub use decode::{DecodeCache, DecodedOp};
mod execute;
pub mod float;
mod mmi;
#[cfg(test)]
mod tests;
pub mod vu;
mod wait;
use emu_common::state_fields;
pub use vu::{Vu0, Vu1};
pub use wait::WaitLoop;

pub trait EeBus {
    fn decode(&mut self, _address: u32, word: u32) -> DecodedOp {
        DecodedOp::new(word)
    }
    /// Borrow a live page for an already authorized local transfer. The
    /// offset is physical and aligned. No borrow survives an instruction.
    fn local_page(&mut self, _base: usize) -> Option<&mut [u8; 4096]> {
        None
    }

    fn load(&mut self, address: u32, bytes: usize) -> Option<u128>;
    fn store(&mut self, address: u32, bytes: usize, value: u128) -> bool;
    fn vu0(&mut self) -> Option<&mut Vu0> {
        None
    }
    /// A side-effect free instruction read, stable until the scheduler deadline.
    fn plain(&self, _address: u32) -> Option<u32> {
        None
    }
    /// True for local memory that can be loaded or stored at the given
    /// width inside a burst. Both operations must succeed without device
    /// effects. Shared memory and registers stay on the scalar path.
    fn local_ram(&self, _address: u32, _bytes: usize) -> bool {
        false
    }
    /// Cycles until the board needs to observe a left/right transfer or
    /// VU0 access. A board without a second processor can group freely.
    fn merge_window(&self) -> u32 {
        u32::MAX
    }
    /// The next word is another local transfer whose retirement will
    /// check the same window. Never extend through a page or delay slot.
    fn adjacent_local(&self, _address: u32) -> bool {
        false
    }
    /// Side-effect-free LW from a location whose value cannot change until
    /// the next scheduler deadline. Read-to-clear registers and FIFOs must
    /// return None, even if their current value happens to be zero.
    fn poll_word(&self, address: u32) -> Option<u32> {
        self.plain(address)
    }
    /// An aligned register read that can retire in a plain burst. The
    /// value must be stable until the scheduler deadline and the read
    /// must not acknowledge a device or advance a FIFO.
    fn burst_word(&self, _address: u32) -> Option<u32> {
        None
    }
    /// Side-effect-free register sample for a proven repeating loop.
    /// A status poll need not be safe for general burst execution.
    fn wait_word(&self, address: u32) -> Option<u32> {
        self.burst_word(address)
    }
    /// A verified read-only EE wait may spend a shorter prefix when a
    /// coprocessor reaches its next visible event. Return 1..=ticks.
    fn wait_grant(&mut self, ticks: u32) -> u32 {
        ticks
    }
    fn yield_requested(&self) -> bool {
        false
    }
    fn syscall(&mut self, _cpu: &mut Cpu) -> bool {
        false
    }
    fn condition(&self) -> bool {
        false
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Retired,
    Stalled,
    Exception(u8),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Entry {
    mask: u32,
    hi: u32,
    lo: [u32; 2],
    written: bool,
}
state_fields!(Entry, mask, hi, lo, written);

impl Entry {
    fn matches(self, addr: u32, asid: u32) -> bool {
        let mask = if self.lo[0] >> 31 != 0 {
            16383
        } else {
            self.mask | 8191
        };
        self.written
            && (self.hi ^ addr) & !mask == 0
            && (self.lo[0] & self.lo[1] & 1 != 0 || (self.hi ^ asid) & 255 == 0)
    }
}

// Direct-mapped host cache of successful 4 KiB translations. A hit
// includes the ASID and access type, so a load never authorizes a store.
// This derived data has no guest-visible state or serialized bytes.
#[derive(Clone)]
struct Translations([(u32, u32); 64]);
impl Translations {
    const EMPTY: Self = Self([(0, 0); 64]);
}
impl PartialEq for Translations {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Translations {}
impl emu_common::state::State for Translations {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        if s.reading() {
            *self = Self::EMPTY;
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Cop0 {
    pub regs: [u32; 32],
    tlb: [Entry; 48],
    pub direct: bool,
    translations: Translations,
    // Register 25 select 0 holds PCCR. Selects 1 and 3 access PCR0/1.
    pcr: [u32; 2],
}
impl emu_common::state::State for Cop0 {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.translations.state(s)?;
        self.regs.state(s)?;
        self.tlb.state(s)?;
        // Old snapshots end this record with the direct-mapping boolean.
        let mut flags = u8::from(self.direct) | (u8::from(self.pcr != [0; 2]) << 1);
        flags.state(s)?;
        self.direct = flags & 1 != 0;
        match flags {
            0 | 1 => self.pcr = [0; 2],
            2 | 3 => self.pcr.state(s)?,
            _ => return Err(emu_common::state::InvalidState),
        }
        Ok(())
    }
}
impl Cop0 {
    #[inline]
    fn cached(&mut self, addr: u32, store: bool) -> Result<u32, u8> {
        if (0x80000000..0xc0000000).contains(&addr) {
            return Ok(addr & 0x1fffffff);
        }
        if self.direct || self.regs[12] & 4 != 0 && addr < 0x80000000 {
            return self.translate(addr, store);
        }
        let key = (addr & !4095) | (self.regs[10] & 255) | (u32::from(store) << 8) | 512;
        let index = ((addr >> 12) ^ (addr >> 18) ^ u32::from(store)) as usize & 63;
        let (tag, page) = self.translations.0[index];
        if tag == key {
            return Ok(page | (addr & 4095));
        }
        let physical = self.translate(addr, store)?;
        self.translations.0[index] = (key, physical & !4095);
        Ok(physical)
    }

    pub fn translate(&self, addr: u32, store: bool) -> Result<u32, u8> {
        if (0x80000000..0xc0000000).contains(&addr) {
            return Ok(addr & 0x1fffffff);
        }
        if self.direct || self.regs[12] & 4 != 0 && addr < 0x80000000 {
            return Ok(match addr >> 28 {
                2 | 3 => addr & 0x0fffffff,
                _ => addr,
            });
        }
        let miss = if store { 3 } else { 2 };
        let e = self
            .tlb
            .iter()
            .find(|e| e.matches(addr, self.regs[10]))
            .ok_or(miss)?;
        if e.lo[0] >> 31 != 0 {
            return Ok(0x70000000 | (addr & 16383));
        }
        let page = ((e.mask | 8191) + 1) >> 1;
        let lo = e.lo[usize::from(addr & page != 0)];
        if lo & 2 == 0 {
            return Err(miss);
        }
        if store && lo & 4 == 0 {
            return Err(1);
        }
        Ok(((lo << 6) & 0x1ffff000 & !(page - 1)) | (addr & (page - 1)))
    }
    pub fn pending(&self) -> bool {
        let s = self.regs[12];
        s & 0x10007 == 0x10001 && s & self.regs[13] & 0x8c00 != 0
    }
    // Plain instructions cannot change interrupt masks. Only an enabled
    // Compare can stop a burst early. Equality means a full wrap remains.
    fn plain_budget(&self, budget: u32) -> u32 {
        let until = self.regs[11].wrapping_sub(self.regs[9]);
        if until != 0 && self.regs[12] & 0x18007 == 0x18001 {
            budget.min(until)
        } else {
            budget
        }
    }
    /// Advance Count and Compare, including cycles spent waiting for the bus.
    pub fn tick(&mut self, n: u32) {
        let r = &mut self.regs;
        if r[11].wrapping_sub(r[9]).wrapping_sub(1) < n {
            r[13] |= 0x8000
        }
        r[9] = r[9].wrapping_add(n);
        let pccr = r[25];
        if pccr >> 31 != 0 && r[12] & 4 == 0 {
            // Processor-cycle event. EXL has its own mask, and level 2
            // exception handlers never count, regardless of KSU.
            let mode = match r[12] & 0x1a {
                0 => 4,
                8 => 8,
                16 => 16,
                24 => 0,
                _ => 2,
            };
            for (i, counter) in self.pcr.iter_mut().enumerate() {
                let control = pccr >> (10 * i);
                if control >> 5 & 31 == 1 && control & mode != 0 {
                    *counter = counter.wrapping_add(n) | (*counter & 0x8000_0000);
                }
            }
        }
    }
    fn control(&mut self, op: u32) -> Result<Option<u32>, u8> {
        let r = &mut self.regs;
        let i = (r[0] & 63) as usize;
        match op {
            1 if i < 48 => {
                let e = self.tlb[i];
                r[5] = e.mask;
                r[10] = e.hi;
                r[2] = e.lo[0];
                r[3] = e.lo[1]
            }
            2 | 6 => {
                let wired = (r[6] as usize).min(47);
                let idx = if op == 6 {
                    wired + r[9] as usize % (48 - wired)
                } else {
                    i
                };
                if idx < 48 {
                    self.translations = Translations::EMPTY;
                    self.tlb[idx] = Entry {
                        mask: r[5] & 0x01ffe000,
                        hi: r[10],
                        lo: [r[2], r[3]],
                        written: true,
                    }
                }
            }
            8 => {
                r[0] = self
                    .tlb
                    .iter()
                    .position(|e| e.matches(r[10], r[10]))
                    .map_or(1 << 31, |i| i as u32)
            }
            24 => {
                let error = r[12] & 4 != 0;
                r[12] &= if error { !4 } else { !2 };
                return Ok(Some(r[if error { 30 } else { 14 }]));
            }
            56 | 57 => {
                if r[12] & 0x20006 != 0 || r[12] & 24 == 0 {
                    r[12] = (r[12] & !0x10000) | ((1 - (op & 1)) << 16)
                }
            }
            _ => return Err(10),
        }
        Ok(None)
    }
}

#[repr(align(64))]
#[derive(Clone, PartialEq, Eq)]
pub struct Cpu {
    pub gpr: [u128; 32],
    pub pc: u32,
    pub next_pc: u32,
    pub hi: u64,
    pub lo: u64,
    pub hi1: u64,
    pub lo1: u64,
    pub sa: u32,
    delay: bool,
    pub cop0: Cop0,
    pub fpr: [u32; 32],
    pub acc: u32,
    pub fcsr: u32,
}
state_fields!(Cpu,gpr,pc,next_pc,hi,lo,hi1,lo1,sa,delay,cop0,fpr,acc,fcsr;
 |s| s.gpr[0]==0 && s.cop0.tlb.iter().all(|e| e.mask&!0x01ffe000==0));

fn sx(v: u32) -> u64 {
    v as i32 as u64
}

// At a taken backward branch the delay slot is pending. A second visit
// with identical state proves that the same path will repeat until the
// next bus event, provided the body only read local memory and executed
// integer instructions. Stores, floating point and MMI discard the sample.
struct LoopState {
    pc: u32,
    target: u32,
    gpr: [u128; 32],
    hi: u64,
    lo: u64,
    sa: u32,
    start: u32,
}

impl LoopState {
    fn check(sample: &mut Option<Self>, cpu: &Cpu, elapsed: u32, left: u32) -> u32 {
        if let Some(prev) = sample
            && prev.pc == cpu.pc
            && prev.target == cpu.next_pc
            && prev.hi == cpu.hi
            && prev.lo == cpu.lo
            && prev.sa == cpu.sa
            && prev.gpr == cpu.gpr
        {
            let period = elapsed - prev.start;
            let skip = left / period * period;
            // A masked Compare can split the same wait into two runs.
            prev.start = elapsed + skip;
            return skip;
        }
        *sample = Some(Self {
            pc: cpu.pc,
            target: cpu.next_pc,
            gpr: cpu.gpr,
            hi: cpu.hi,
            lo: cpu.lo,
            sa: cpu.sa,
            start: elapsed,
        });
        0
    }
}

impl Cpu {
    pub fn new(pc: u32) -> Self {
        let mut regs = [0; 32];
        regs[15] = 0x2e20;
        regs[12] = 0x70000000;
        regs[1] = 47;
        Self {
            gpr: [0; 32],
            pc,
            next_pc: pc.wrapping_add(4),
            hi: 0,
            lo: 0,
            hi1: 0,
            lo1: 0,
            sa: 0,
            delay: false,
            cop0: Cop0 {
                regs,
                tlb: [Entry::default(); 48],
                direct: true,
                translations: Translations::EMPTY,
                pcr: [0; 2],
            },
            fpr: [0; 32],
            acc: 0,
            fcsr: 0x1000001,
        }
    }
    pub fn power_on() -> Self {
        let mut cpu = Self::new(0xbfc00000);
        cpu.cop0.direct = false;
        cpu.cop0.regs[12] = 0x70400004;
        cpu
    }
    pub fn write(&mut self, r: usize, v: u64) {
        if r != 0 {
            self.gpr[r] = (self.gpr[r] & (!0u128 << 64)) | v as u128
        }
    }
    pub fn irq(&mut self, intc: bool, dmac: bool) {
        self.cop0.regs[13] =
            (self.cop0.regs[13] & !0xc00) | (u32::from(intc) << 10) | (u32::from(dmac) << 11)
    }
    fn translate_aligned(&mut self, a: u32, store: bool, align: u32) -> Result<u32, u8> {
        if a & (align - 1) != 0 {
            Err(if store { 5 } else { 4 })
        } else {
            self.cop0.cached(a, store)
        }
    }
    fn address(&mut self, a: u32, store: bool, align: u32) -> Result<u32, u8> {
        let result = self.translate_aligned(a, store, align);
        if result.is_err() {
            self.cop0.regs[8] = a;
            self.cop0.regs[10] = (a & !8191) | (self.cop0.regs[10] & 255)
        }
        result
    }
    fn advance_pc(&mut self) {
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        self.delay = false;
    }
    pub fn step(&mut self, bus: &mut impl EeBus) -> Step {
        let pc = self.pc;
        let delay = self.delay;
        let fetched = if self.cop0.pending() {
            Err(0)
        } else {
            self.address(pc, false, 4)
                .and_then(|a| bus.load(a, 4).ok_or(6))
                .map(|word| word as u32)
        };
        // Keep the PC and any pending branch intact while the board clocks
        // VU0. An interrupt can still be taken before the next retry.
        if let Ok(word) = fetched
            && word >> 26 == 18
            && bus.vu0().is_some_and(|vu| vu.interlocked(word))
        {
            self.cop0.tick(1);
            return Step::Stalled;
        }
        let result = fetched.and_then(|word| {
            self.advance_pc();
            self.execute::<false>(bus, word, pc)
        });
        self.gpr[0] = 0;
        self.cop0.tick(1);
        let Err(code) = result else {
            return Step::Retired;
        };
        let r = &mut self.cop0.regs;
        let nested = r[12] & 2 != 0;
        if !nested {
            r[14] = pc.wrapping_sub(4 * u32::from(delay));
            r[13] = (r[13] & 0x7fffffff) | (u32::from(delay) << 31);
        }
        r[13] = (r[13] & !0x7c) | ((code as u32) << 2);
        r[12] |= 2;
        let base = if r[12] & 0x400000 != 0 {
            0xbfc00200
        } else {
            0x80000000
        };
        self.pc = base
            + match code {
                0 => 0x200,
                2 | 3 if !nested => 0,
                _ => 0x180,
            };
        self.next_pc = self.pc + 4;
        self.delay = false;
        Step::Exception(code)
    }

    /// LW / optional ANDI and padding / BEQZ or BNEZ. The delay slot can
    /// set the sampled register to a constant, e.g. the mask for a later
    /// acknowledgement. No other register or device may change in the loop.
    fn polling_loop(&mut self, bus: &impl EeBus, pc: u32, load: u32, left: u32) -> Option<u32> {
        let base = (load >> 21 & 31) as usize;
        let rt = load >> 16 & 31;
        if rt == 0 || rt as usize == base {
            return None;
        }
        let second = bus.plain(pc + 4)?;
        let masked = second >> 16 == (12 << 10 | rt << 5 | rt);
        let mut period = if masked { 4 } else { 3 };
        let branch = loop {
            if period > left || (pc & 4095) + 4 * period > 4096 {
                return None;
            }
            let word = if period == 3 {
                second
            } else {
                bus.plain(pc + 4 * (period - 2))?
            };
            if word != 0 {
                break word;
            }
            if period >= 10 {
                return None;
            }
            period += 1;
        };
        if (branch & !(1 << 26)) >> 16 != (4 << 10 | rt << 5) {
            return None;
        }
        let slot = bus.plain(pc + 4 * (period - 1))?;
        if slot != 0 && slot >> 16 != (9 << 10 | rt) {
            return None;
        }
        let back = -(branch as i16 as i32) as u32;
        if back == period && pc & 4095 >= 4 && left > period {
            // Clang sometimes places the address ORI inside the loop.
            // Count it on the back edge only if it reproduces the current
            // base and its source survives both LW and the delay slot.
            let setup = bus.plain(pc - 4)?;
            let src = setup >> 21 & 31;
            if setup >> 26 != 13
                || (setup >> 16 & 31) as usize != base
                || src == rt
                || self.gpr[src as usize] as u64 | u64::from(setup as u16) != self.gpr[base] as u64
            {
                return None;
            }
            period += 1;
        } else if back != period - 1 {
            return None;
        }
        let addr = (self.gpr[base] as u32).wrapping_add_signed(load as i16 as i32);
        if addr & 3 != 0 {
            return None;
        }
        let value = bus.poll_word(self.cop0.cached(addr, false).ok()?)?;
        let result = if masked {
            u64::from(value & second & 65535)
        } else {
            sx(value)
        };
        if (result == 0) != (branch >> 26 == 4) {
            return None;
        }
        self.write(
            rt as usize,
            if slot == 0 {
                result
            } else {
                slot as i16 as i64 as u64
            },
        );
        Some(left / period * period)
    }

    // Context switches often move a whole register file to or from a
    // stack frame. Decode adjacent transfers with one translation, staying
    // on both original pages. Fetch the next word *after* each store so
    // writes to later instructions remain visible.
    fn register_stream(
        &mut self,
        bus: &mut impl EeBus,
        pc: u32,
        word: u32,
        left: u32,
        visit: &mut impl FnMut(u32, u32),
    ) -> u32 {
        let op = word >> 26;
        let rs = (word >> 21 & 31) as usize;
        let rt = (word >> 16 & 31) as usize;
        let width = if op <= 31 { 16 } else { 4 };
        let store = matches!(op, 31 | 57);
        let addr = (self.gpr[rs] as u32).wrapping_add_signed(word as i16 as i32);
        if width == 4 && addr & 3 != 0 {
            return 0;
        }
        let addr = addr & !(width - 1);
        let Ok(base) = self.cop0.cached(addr, store) else {
            return 0;
        };
        let mut n = 0;
        let limit = left
            .min(32 - rt as u32)
            .min((4096 - (pc & 4095)) / 4)
            .min((4096 - (base & 4095)) / width);
        while n < limit {
            let index = rt + n as usize;
            let p = base + n * width;
            if !bus.local_ram(p, width as usize) {
                break;
            }
            if n != 0 {
                let Some(offset) = (word as i16).checked_add((n * width) as i16) else {
                    break;
                };
                let expected = ((word & !65535) + (n << 16)) | u32::from(offset as u16);
                if bus.yield_requested() || bus.plain(pc + 4 * n) != Some(expected) {
                    break;
                }
                visit(pc + 4 * n, expected);
            }
            if store {
                let value = if op == 31 {
                    self.gpr[index]
                } else {
                    self.fpr[index] as u128
                };
                if !bus.store(p, width as usize, value) {
                    break;
                }
            } else {
                let Some(value) = bus.load(p, width as usize) else {
                    break;
                };
                if op == 49 {
                    self.fpr[index] = value as u32;
                } else if index != 0 {
                    self.gpr[index] = value;
                }
            }
            n += 1;
            if op == 30 && rs == index {
                break;
            }
        }
        self.pc = self.pc.wrapping_add(n * 4);
        self.next_pc = self.pc.wrapping_add(4);
        n
    }

    /// Skip only complete iterations. All loop detectors stop before a Count
    /// interrupt, bus deadline, unmodelled delay slot or instruction page end.
    pub fn run_plain_until_scalar(&mut self, bus: &mut impl EeBus, budget: u32) -> u32 {
        self.run_burst(bus, budget, |_, _| {})
    }

    /// Visit each instruction the burst decoder examines. Rejected words
    /// may be visited again at the next deadline. Skipped loop iterations
    /// cost guest cycles but require no further decoder visits.
    #[cfg(any(test, feature = "ps2-debug"))]
    pub fn run_observed(
        &mut self,
        bus: &mut impl EeBus,
        budget: u32,
        visit: impl FnMut(u32, u32),
    ) -> u32 {
        self.run_burst(bus, budget, visit)
    }

    fn run_burst(
        &mut self,
        bus: &mut impl EeBus,
        budget: u32,
        mut visit: impl FnMut(u32, u32),
    ) -> u32 {
        if self.cop0.pending() {
            return 0;
        }
        let before_compare = self.cop0.regs[11]
            .wrapping_sub(self.cop0.regs[9])
            .wrapping_sub(1);
        let budget = self.cop0.plain_budget(budget);
        let mut elapsed = 0;
        let mut sample = None;
        // Plain instructions cannot modify CP0. Keep the current 4 KiB
        // translation only for this burst, including jumps within the page.
        let mut page = None;
        let mut pipe = Pipeline::read(self);
        while elapsed < budget && !bus.yield_requested() {
            let pc = pipe.pc;
            if pc & 3 != 0 {
                break;
            }
            let a = match page {
                Some((virt, phys)) if virt == pc >> 12 => phys | (pc & 4095),
                _ => {
                    let Ok(a) = self.cop0.cached(pc, false) else {
                        break;
                    };
                    page = Some((pc >> 12, a & !4095));
                    a
                }
            };
            let Some(w) = bus.plain(a) else { break };
            visit(a, w);
            if w == 0 {
                pipe.advance();
                elapsed += 1;
                continue;
            }
            let left = (budget - elapsed).min(before_compare.wrapping_sub(elapsed));
            let op = w >> 26;
            // COP1 arithmetic uses the floating-point register fields
            // directly. It can neither issue a branch nor write a GPR.
            if op == 17 && matches!(w >> 21 & 31, 16 | 20) {
                if self.floating(w).is_err() {
                    break;
                }
                sample = None;
                pipe.advance();
                elapsed += 1;
                continue;
            }
            // Only J, BEQ, ADDIU and LW can start a loop recognized below.
            if matches!(op, 2 | 4 | 9 | 35)
                && !pipe.delay
                && pipe.next_pc == pc.wrapping_add(4)
                && a & 4095 <= 4084
                && left >= 3
            {
                let r = (w >> 16 & 31) as usize;
                let val = self.gpr[r] as u64;
                let skip = if (w == 0x1000ffff
                    || op == 2 && (w << 2) & 0xfffffff == pipe.pc & 0xfffffff)
                    && bus.plain(a + 4) == Some(0)
                {
                    left / 2 * 2
                } else if w >> 16 == 0x1000 && (-32..=-2).contains(&(w as i16)) {
                    // A backwards unconditional branch around NOPs (or EI when
                    // EIE is already enabled, as in the ROM0 kernel idle thread).
                    let idle = |ins: u32| {
                        ins == 0 || (ins == 0x42000038 && self.cop0.regs[12] & 0x10000 != 0)
                    };
                    let n = -(w as i16 as i32) as u32;
                    let period = n + 1;
                    if left >= period
                        && (a & 4095) >= (n - 1) * 4
                        && bus.plain(a + 4).is_some_and(idle)
                        && (1..n).all(|i| bus.plain(a - 4 * i).is_some_and(idle))
                    {
                        left / period * period
                    } else {
                        0
                    }
                } else if w & 0xfc00ffff == 0x2400ffff
                    && w >> 21 & 31 == r as u32
                    && (2..=0x7fffffff).contains(&val)
                    && bus.plain(a + 4) == Some(0x1400fffe | ((r as u32) << 21))
                    && bus.plain(a + 8) == Some(0)
                {
                    let n = (val as u32 - 1).min(left / 3);
                    self.write(r, val - n as u64);
                    n * 3
                } else if op == 35 {
                    self.polling_loop(bus, a, w, left).unwrap_or(0)
                } else {
                    0
                };
                if skip > 0 {
                    elapsed += skip;
                    continue;
                }
            }
            // SPECIAL and integer control flow benefit from the flattened
            // dispatch. Transfers already identify the operation in the
            // primary opcode and need only the two adjacent register fields.
            if op <= 25 && bus.decode(a, w).integer(self, &mut pipe) {
                elapsed += 1;
                if pipe.delay && pipe.next_pc < pipe.pc && left > 64 {
                    pipe.commit(self);
                    elapsed += LoopState::check(&mut sample, self, elapsed, left - 1);
                }
                continue;
            }
            // Only retire instructions which cannot trap or touch a device.
            // Leave the faulting PC and delay slot intact for step().
            let decoded = DecodedOp::new(w);
            let plain = match op {
                0 => {
                    matches!(w & 63, 4|6|7|10|11|15..=20|22..=27|40|41|56|58..=60|62|63)
                }
                1 => matches!(w >> 16 & 31, 0..=3|16..=19|24|25),
                47 | 51 => true,
                17 if matches!(w >> 21 & 31, 0 | 2 | 4 | 6 | 8) => {
                    sample = None;
                    true
                }
                28 => {
                    sample = None;
                    if self
                        .mmi(
                            w,
                            decoded.rs as usize,
                            decoded.rt as usize,
                            (w >> 11 & 31) as usize,
                        )
                        .is_err()
                    {
                        break;
                    }
                    self.gpr[0] = 0;
                    pipe.advance();
                    elapsed += 1;
                    continue;
                }
                18 | 54 | 62 => {
                    // An idle VU0 stays idle until a launch or the next
                    // DMA grant. Leave microprograms and interlocks to
                    // step(), including noninterlocked access during a run.
                    // Preserve the original IOP boundary even on long grants.
                    let window = bus.merge_window();
                    if elapsed >= window {
                        break;
                    }
                    let Some(vu) = bus.vu0() else { break };
                    if vu.running {
                        break;
                    }
                    if op == 18 {
                        match w >> 21 & 31 {
                            1 | 2 | 5 | 6 => (),
                            16..=31 if vu::local_macro(w) => (),
                            _ => break,
                        }
                        if self.cop2(vu, w).is_err() {
                            break;
                        }
                        self.gpr[0] = 0;
                    } else {
                        let base = self.gpr[decoded.rs as usize] as u32;
                        let addr = base.wrapping_add_signed(w as i16 as i32);
                        let rt = decoded.rt as usize;
                        if self.transfer::<true>(bus, op, rt, addr).is_err() {
                            break;
                        }
                    }
                    // LoopState only tracks changes to the EE registers.
                    sample = None;
                    pipe.advance();
                    elapsed += 1;
                    if budget > window
                        && (elapsed >= window
                            || pipe.pc != pc.wrapping_add(4)
                            || a & 4095 > 4088
                            || !bus.adjacent_local(a + 4))
                    {
                        break;
                    }
                    continue;
                }
                26 | 27 | 34 | 38 | 42 | 44..=46 => {
                    let window = bus.merge_window();
                    if elapsed >= window {
                        break;
                    }
                    let base = self.gpr[decoded.rs as usize] as u32;
                    let addr = base.wrapping_add_signed(w as i16 as i32);
                    let rt = decoded.rt as usize;
                    if self.merge::<true>(bus, op, rt, addr).is_err() {
                        break;
                    }
                    if op >= 40 {
                        sample = None;
                    }
                    pipe.advance();
                    elapsed += 1;
                    if budget > window
                        && (elapsed >= window
                            || pipe.pc != pc.wrapping_add(4)
                            || a & 4095 > 4088
                            || !bus.adjacent_local(a + 4))
                    {
                        break;
                    }
                    continue;
                }
                30..=33 | 35..=37 | 39..=41 | 43 | 49 | 55 | 57 | 63 => {
                    if matches!(op, 31 | 40 | 41 | 43 | 49 | 57 | 63) {
                        sample = None;
                    }
                    if matches!(op, 30 | 31 | 49 | 57)
                        && left >= 3
                        && !pipe.delay
                        && pipe.next_pc == pc.wrapping_add(4)
                        && a & 4095 <= 4088
                        && bus.plain(a + 4)
                            == Some(w.wrapping_add(65536 + if op <= 31 { 16 } else { 4 }))
                    {
                        pipe.commit(self);
                        let n = self.register_stream(bus, a, w, left, &mut visit);
                        if n == 0 {
                            break;
                        }
                        pipe = Pipeline::read(self);
                        elapsed += n;
                        continue;
                    }
                    let base = self.gpr[decoded.rs as usize] as u32;
                    let addr = base.wrapping_add_signed(w as i16 as i32);
                    let rt = decoded.rt as usize;
                    // Fold width and register class for the common word transfers.
                    let result = match op {
                        35 => self.transfer::<true>(bus, 35, rt, addr),
                        43 => self.transfer::<true>(bus, 43, rt, addr),
                        55 => self.transfer::<true>(bus, 55, rt, addr),
                        63 => self.transfer::<true>(bus, 63, rt, addr),
                        49 => self.transfer::<true>(bus, 49, rt, addr),
                        57 => self.transfer::<true>(bus, 57, rt, addr),
                        _ => self.transfer::<true>(bus, op, rt, addr),
                    };
                    if result.is_err() {
                        break;
                    }
                    pipe.advance();
                    elapsed += 1;
                    continue;
                }
                _ => false,
            };
            if !plain {
                break;
            }
            pipe.advance();
            pipe.commit(self);
            let result = self.execute::<true>(bus, w, pc);
            pipe = Pipeline::read(self);
            debug_assert_eq!(result, Ok(()));
            elapsed += 1;
            if pipe.delay && pipe.next_pc < pipe.pc && left > 64 {
                elapsed += LoopState::check(&mut sample, self, elapsed, left - 1);
            }
        }
        pipe.commit(self);
        self.cop0.tick(elapsed);
        elapsed
    }
}
