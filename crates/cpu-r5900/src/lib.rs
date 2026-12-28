//! Interpreter for the PS2 Emotion Engine. Bus transactions use physical
//! addresses, except for the dedicated 0x70000000 scratchpad aperture.
#![no_std]
extern crate alloc;

mod burst;
mod execute;
pub mod float;
mod mmi;
mod steps;
#[cfg(test)]
mod tests;
pub mod vu;
mod wait;
use emu_common::state_fields;
pub use vu::{Vu0, Vu1};
pub use wait::WaitLoop;

pub trait EeBus {
    /// Borrow a live page of local memory. The base is physical and
    /// aligned. No borrow survives an instruction.
    fn local_page(&mut self, _base: usize) -> Option<&mut [u8; 4096]> {
        None
    }
    /// Pages, as in `WaitLoop::page_bit`, that a burst must not load from
    /// or store to without `local_ram` or `local_store`. They stay the same
    /// during a burst.
    fn guards(&self) -> [u64; 2] {
        [u64::MAX; 2]
    }

    fn load(&mut self, address: u32, bytes: usize) -> Option<u128>;
    fn store(&mut self, address: u32, bytes: usize, value: u128) -> bool;
    fn vu0(&mut self) -> Option<&mut Vu0> {
        None
    }
    /// CMSAR1 reads back the last entry written, independent of TPC.
    fn vu1_entry(&self) -> u16 {
        0
    }
    /// A CTC2 to CMSAR1 starts a microprogram directly, bypassing VIF1.
    fn start_vu1(&mut self, _entry: u16) {}
    /// VU1's byte of the shared FBRST or VPU_STAT register.
    fn vu1_control(&self, register: usize) -> u32 {
        u32::from(register == 29 && self.vu1_busy())
    }
    fn write_vu1_fbrst(&mut self, _value: u32) {}
    /// VBS1 in VPU_STAT, which is also the branch condition of COP2.
    fn vu1_busy(&self) -> bool {
        false
    }
    /// A side-effect free instruction read, stable until the scheduler deadline.
    fn plain(&self, _address: u32) -> Option<u32> {
        None
    }
    /// Whether `code` can read this page.
    fn has_code(&self, _address: u32) -> bool {
        true
    }
    /// As `plain`, in a page that has code.
    fn code(&self, address: u32) -> u32 {
        self.plain(address).unwrap()
    }
    /// True for local memory that can be loaded or stored at the given
    /// width inside a burst. Both operations must succeed without device
    /// effects. Shared memory and registers stay on the scalar path.
    fn local_ram(&self, _address: u32, _bytes: usize) -> bool {
        false
    }
    /// As local_ram, for a store. A device that is behind the CPU may
    /// still have to read the current contents.
    fn local_store(&self, address: u32, bytes: usize) -> bool {
        self.local_ram(address, bytes)
    }
    /// A burst may fetch from this physical page until its deadline.
    fn fetch_page(&self, _address: u32) -> bool {
        true
    }
    /// Cycles in which no device can change VU0 or start it.
    fn vu0_window(&self) -> u32 {
        u32::MAX
    }
    /// VU0 as it is this many cycles into a burst. With `launch`, a program
    /// starts there. None if a device depends on the cycle of its end.
    fn vu0_at(&mut self, _elapsed: u32, _launch: bool) -> Option<&mut Vu0> {
        None
    }
    /// Run VU0 on until it accepts this instruction, for up to `limit`
    /// cycles. Return how many that took.
    fn vu0_wait(&mut self, _word: u32, _limit: u32) -> u32 {
        0
    }
    /// The kernel is guest code, so nobody else looks at an exception.
    fn kernel(&self) -> bool {
        false
    }
    /// What may have changed this many cycles into a burst unknown to the
    /// CPU: the INTC line (bit 0), the DMAC line (bit 1) and the branch
    /// condition of COP0 (bit 2).
    fn unseen(&self, _elapsed: u32) -> u32 {
        0
    }
    /// Side-effect-free LW from a location whose value cannot change until
    /// the next scheduler deadline. Read-to-clear registers and FIFOs must
    /// return None, even if their current value happens to be zero.
    fn poll_word(&self, address: u32) -> Option<u32> {
        self.plain(address)
    }
    /// Attempt one aligned SW at this point in a burst. A successful
    /// store must commute with every outstanding device grant and must
    /// preserve the current deadlines and interrupt lines. A refusal
    /// has no side effects. The caller retries it after synchronization.
    fn burst_store(&mut self, _address: u32, _value: u32, _elapsed: u32) -> bool {
        false
    }

    /// One aligned SW at the start of a synchronized grant. An accepted
    /// store retires by itself so the board can resample its deadlines
    /// and interrupt lines. A refusal must have no side effects.
    fn solo_store(&mut self, _address: u32, _value: u32) -> bool {
        false
    }

    /// An aligned register read that can retire in a plain burst. The
    /// value must still be exact this many cycles into the burst and the
    /// read must not acknowledge a device or advance a FIFO.
    fn burst_word(&self, _address: u32, _elapsed: u32) -> Option<u32> {
        None
    }
    /// Side-effect-free register sample for a proven repeating loop.
    /// A status poll need not be safe for general burst execution.
    fn wait_word(&self, address: u32) -> Option<u32> {
        self.burst_word(address, 0)
    }
    /// A verified read-only EE wait may spend a shorter prefix when a
    /// device reaches its next visible event: an interrupt, a write to a
    /// watched page or a changed sample. Return 1..=ticks.
    fn wait_grant(&mut self, ticks: u32, _pages: u64, _samples: &[(u32, u32)]) -> u32 {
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

/// Successful 4 KiB translations for loads and for stores, so a load never
/// authorizes a store. Direct-mapped by virtual page. This derived data has
/// no guest-visible state or serialized bytes.
#[derive(Clone)]
#[repr(C)]
struct Pages {
    /// What a tag holds besides the virtual page: the ASID, above four
    /// bits that are zero.
    space: u32,
    /// The map around the TLB that the entries belong to.
    mode: u32,
    /// Hashed pages that the current burst has to load from or store to
    /// with every check.
    guards: [u64; 2],
    /// Where straight code has to stop, and the instructions that the chain
    /// may still run from there on.
    stop: u32,
    rest: u32,
    /// The last instruction in a burst that changed more than the integer
    /// registers, until someone clears this.
    impure: u32,
    /// Somebody has, so the sample of a loop is void.
    stale: bool,
    /// Tags, and physical pages with their number in `guards`.
    entries: [[(u32, u32); PAGES]; 2],
}
const PAGES: usize = 256;
impl Pages {
    /// An empty entry has the tag of a page that another entry holds. No
    /// low bits would do: an unaligned address can have any of them.
    const EMPTY: Self = {
        let mut entries = [[(0, 0); PAGES]; 2];
        entries[0][0].0 = 4096;
        entries[1][0].0 = 4096;
        Self {
            space: 0,
            mode: 0,
            guards: [0; 2],
            stop: 0,
            rest: 0,
            impure: 0,
            stale: true,
            entries,
        }
    };
}
impl PartialEq for Pages {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Pages {}
impl emu_common::state::State for Pages {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        if s.reading() {
            *self = Self::EMPTY;
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
#[repr(C)]
pub struct Cop0 {
    pub regs: [u32; 32],
    pub direct: bool,
    // Register 25 select 0 holds PCCR. Selects 1 and 3 access PCR0/1.
    pcr: [u32; 2],
    // Register 24 select 0 holds BPC. Selects 2 to 7 hold the instruction
    // and data addresses, the data value and their respective masks.
    breakpoint: [u32; 6],
    tlb: [Entry; 48],
    pages: Pages,
}
impl emu_common::state::State for Cop0 {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.pages.state(s)?;
        self.regs.state(s)?;
        self.tlb.state(s)?;
        // Old snapshots end this record with the direct-mapping boolean.
        let mut flags = u8::from(self.direct)
            | (u8::from(self.pcr != [0; 2]) << 1)
            | (u8::from(self.breakpoint != [0; 6]) << 2);
        flags.state(s)?;
        if flags & !7 != 0 {
            return Err(emu_common::state::InvalidState);
        }
        self.direct = flags & 1 != 0;
        if flags & 2 != 0 {
            self.pcr.state(s)?;
        } else {
            self.pcr = [0; 2];
        }
        if flags & 4 != 0 {
            self.breakpoint.state(s)?;
        } else {
            self.breakpoint = [0; 6];
        }
        Ok(())
    }
}
impl Cop0 {
    /// Select the entries for the present ASID and address map.
    fn space(&mut self) {
        let mode = u32::from(self.direct) | self.regs[12] & 4;
        if self.pages.mode != mode {
            self.pages = Pages::EMPTY;
            self.pages.mode = mode;
        }
        self.pages.space = (self.regs[10] & 255) << 4;
    }
    fn cached(&mut self, addr: u32, store: bool) -> Result<u32, u8> {
        self.space();
        let tag = addr & !4095 | self.pages.space;
        let entry = &mut self.pages.entries[usize::from(store)][(addr >> 12) as usize % PAGES];
        if entry.0 == tag {
            return Ok(entry.1 & !4095 | addr & 4095);
        }
        let physical = self.translate(addr, store)?;
        let page = physical & !4095;
        self.pages.entries[usize::from(store)][(addr >> 12) as usize % PAGES] =
            (tag, page | WaitLoop::page_number(page));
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
    /// The INTC (bit 0) and DMAC (bit 1) lines the core would take at once.
    pub fn enabled_lines(&self) -> u32 {
        let s = self.regs[12];
        if s & 0x10007 == 0x10001 {
            s >> 10 & 3
        } else {
            0
        }
    }
    // Until an instruction changes COP0, only an enabled Compare can stop a
    // burst early. Equality means a full wrap remains.
    pub fn plain_budget(&self, budget: u32) -> u32 {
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
                    self.pages = Pages::EMPTY;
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

// What most instructions use comes first, within reach of short offsets.
#[repr(C, align(64))]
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
    pub fpr: [u32; 32],
    pub acc: u32,
    pub fcsr: u32,
    pub cop0: Cop0,
}
state_fields!(Cpu,gpr,pc,next_pc,hi,lo,hi1,lo1,sa,delay,cop0,fpr,acc,fcsr;
 |s| s.gpr[0]==0 && s.cop0.tlb.iter().all(|e| e.mask&!0x01ffe000==0));

fn sx(v: u32) -> u64 {
    v as i32 as u64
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
                pages: Pages::EMPTY,
                pcr: [0; 2],
                breakpoint: [0; 6],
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
        let fetched = if self.cop0.pending() {
            Err(0)
        } else {
            self.address(self.pc, false, 4)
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
        self.finish(bus, fetched)
    }
    /// Execute the instruction at the PC, or enter the handler for what came
    /// in its place.
    fn finish(&mut self, bus: &mut impl EeBus, fetched: Result<u32, u8>) -> Step {
        let (pc, delay) = (self.pc, self.delay);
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
}
