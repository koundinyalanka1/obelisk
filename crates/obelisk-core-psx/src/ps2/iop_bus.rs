use super::{Medium, cdvd::Cdvd, firmware::Rom, sif::Sif, sio2::Sio2};
use crate::devices::timers::{TimerReg, Timers};
use audio_spu::Spu2;
use cpu_r3000a::{Bus, BusFault, PlainMemory, Width};
use emu_common::{PageRam, state_fields};

// KSEG2 is decoded before segment aliases. PS2tek places cache control
// here and PS2SDK LOADCORE saves and restores this word around a flush.
// Applying the physical mask first would read a word of boot ROM.
const CACHE_CONTROL: u32 = 0xfffe_0130;
const CACHE_LAST: u32 = CACHE_CONTROL + 3;
pub(super) const CACHE_ZERO_BITS: u32 = (1 << 6) | (1 << 10);

fn mmio_address(a: u32) -> u32 {
    if a & !3 == CACHE_CONTROL {
        a
    } else {
        a & 0x1fff_ffff
    }
}

// ps2-debug: the IOP PC before its last single step, and a CDVD command
// traced since, so the scheduler can report the command's caller.
pub(super) static DEBUG_IOP_PC: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(super) static DEBUG_NCMD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(super) struct Iop {
    pub ram: PageRam<{ 2 << 20 }>,
    scratch: [u8; 1024],
    pub sif: Sif,
    pub cdvd: Cdvd,
    pub sio: Sio2,
    pub(super) usb: super::ohci::Ohci,
    pub(super) expansion: super::expansion::Expansion,
    // SSBUSC base, delay and common configuration. See PS2tek's IOP
    // SSBUSC exports and the register addresses used by PS2SDK ssbusc.
    pub(super) ssbus: [[u32; 9]; 2],
    pub(super) cache_control: u32,
    pub spu: Spu2,
    pub interrupts: crate::devices::irq::IopInterrupts,
    control: u32,
    pub timers: Timers,
    wide: [[u32; 4]; 3],
    // Local to a scheduler run. All exits synchronize before exposing state.
    pending_ticks: u32,
    // Sound RAM is private to SPU2. Defer mixing only when neither
    // DMA channel nor an IRQ watch can observe intermediate samples.
    audio_ticks: u32,
    #[cfg(feature = "ps2-metrics")]
    pub(super) mix_blocks: u64,
    pub(super) clock_limit: u32,
    dma: [[u32; 4]; 13],
    dpcr: [u32; 2],
    dicr: [u32; 2],
    left: [u32; 13],
    sif_tag: [u32; 2],
    // RAM words, with their previous contents, that the processor has
    // changed ahead of the board.
    pub(super) undo: Vec<(u32, u32)>,
    // EE address and length of pending FILEIO console writes.
    #[cfg(feature = "ps2-debug")]
    pub(super) tty: Option<Vec<(u32, u32)>>,
}
state_fields!(
    Iop, ram, scratch, sif, cdvd, sio, spu, interrupts, control, timers, wide, dma, dpcr, dicr,
    left, sif_tag
);
impl Iop {
    pub fn new(medium: impl Into<Medium>) -> Option<Self> {
        Some(Self {
            ram: PageRam::new()?,
            scratch: [0; 1024],
            sif: Default::default(),
            cdvd: Cdvd::new(medium),
            sio: Sio2::new()?,
            usb: Default::default(),
            expansion: Default::default(),
            ssbus: Default::default(),
            cache_control: 0,
            spu: Spu2::new()?,
            interrupts: Default::default(),
            control: 0,
            timers: Timers::new(false, false),
            wide: [[0; 4]; 3],
            pending_ticks: 0,
            audio_ticks: 0,
            #[cfg(feature = "ps2-metrics")]
            mix_blocks: 0,
            clock_limit: 0,
            dma: [[0; 4]; 13],
            dpcr: [0; 2],
            dicr: [0; 2],
            left: [0; 13],
            sif_tag: [0; 2],
            undo: Vec::new(),
            #[cfg(feature = "ps2-debug")]
            tty: std::env::var_os("OBELISK_PS2_TTY").map(|_| Vec::new()),
        })
    }
    pub fn reset(&mut self) {
        self.ram.as_mut_slice().fill(0);
        self.scratch.fill(0);
        self.sif = Default::default();
        self.cdvd.reset();
        self.sio.reset();
        self.usb = Default::default();
        self.expansion = Default::default();
        self.ssbus = Default::default();
        self.cache_control = 0;
        self.spu.reset();
        self.interrupts = Default::default();
        self.control = 0;
        self.timers = Timers::new(false, false);
        self.wide = [[0; 4]; 3];
        self.pending_ticks = 0;
        self.audio_ticks = 0;
        self.clock_limit = 0;
        self.dma = [[0; 4]; 13];
        self.dpcr = [0; 2];
        self.dicr = [0; 2];
        self.left = [0; 13];
        self.sif_tag = [0; 2];
    }
    pub fn irq(&self) -> bool {
        self.control & 1 != 0 && self.interrupts.pending()
    }
    /// Runs one drive access and raises the IOP interrupt once per reason
    /// bit it newly sets. I_STAT latches edges, so a reason left pending,
    /// as while CDVDMAN's handler issues the next read from its callback
    /// before acknowledging, must not interrupt again.
    pub(super) fn drive<R>(&mut self, access: impl FnOnce(&mut Cdvd) -> R) -> R {
        let before = self.cdvd.irq;
        let result = access(&mut self.cdvd);
        if self.cdvd.irq & !before != 0 {
            self.interrupts.latch(4)
        }
        result
    }
    /// Cycles before a device can interrupt the processor or change its
    /// RAM, provided that the EE does not write to either.
    pub(super) fn quiet_ticks(&self) -> u32 {
        if !self.dma_waiting() {
            return 0;
        }
        let n = self.clock_limit.saturating_sub(1);
        self.cdvd.ticks_to_read().map_or(n, |t| n.min(t))
    }
    // Only valid strictly inside clock_limit. In that interval channels
    // 4 and 7 are idle or writing to full AutoDMA buffers on either SPU2
    // core. SIF1 can wait for its next tag or payload, but an END tag
    // with no remaining words can still signal completion. The drive takes
    // most of the time between two sectors to find the next one.
    pub(super) fn dma_waiting(&self) -> bool {
        let started = |ch: usize| self.dma[ch][2] & 0x1000000 != 0;
        !(started(9) || started(11) || started(12))
            && (!started(3) || self.left[3] != 0 && self.cdvd.empty())
            && (!started(10)
                || self.sif.to_iop.empty() && (self.left[10] != 0 || self.sif_tag[1] >> 31 == 0))
    }
    fn clock_deadline(&self) -> u32 {
        // Sound DMA can touch the IRQ address after the sample clock runs.
        // A blocked AutoDMA writer can only resume after a sample or MMIO.
        for (core, ch) in [(0, 4), (1, 7)] {
            let control = self.dma[ch][2];
            if control & 0x1000000 != 0 && (control & 1 == 0 || self.spu.dma_ready(core)) {
                return 0;
            }
        }
        let mut limit = self.timers.horizon(u16::MAX, None);
        if !self.private_audio() {
            limit = limit.min(self.spu.ticks_to_sample());
        }
        for (i, &[count, mode, target, phase]) in self.wide.iter().enumerate() {
            if i == 0 && mode & 256 != 0 {
                continue; // Horizontal blanking always ends the batch.
            }
            let shift = [0, 3, 4, 8][(mode >> 13) as usize & 3];
            // Stop at the first comparison or wrap, even for a masked IRQ:
            // a target reset changes the next comparison.
            let increments = if count < target {
                u64::from(target - count)
            } else {
                (1u64 << 32) - u64::from(count)
            };
            let ticks = (increments << shift).saturating_sub(u64::from(phase));
            limit = u64::from(limit).min(ticks) as u32;
        }
        limit.min(self.usb.deadline())
    }
    fn private_audio(&self) -> bool {
        (self.dma[4][2] | self.dma[7][2]) & 0x1000000 == 0 && !self.spu.irq_watch()
    }
    fn mix_pending(&mut self) {
        let ticks = std::mem::take(&mut self.audio_ticks);
        #[cfg(feature = "ps2-metrics")]
        if ticks >= self.spu.ticks_to_sample() {
            self.mix_blocks += 1;
        }
        self.spu.advance(ticks);
        if self.spu.take_irq() {
            self.interrupts.latch(1 << 9)
        }
    }
    pub(super) fn sync_clocks(&mut self) {
        self.sync_timers();
        if self.audio_ticks != 0 {
            self.mix_pending();
        }
    }
    fn sync_timers(&mut self) {
        self.clock_limit = 0;
        let elapsed = std::mem::take(&mut self.pending_ticks);
        if elapsed != 0 {
            self.clock(elapsed, false);
        }
    }
    fn clock(&mut self, ticks: u32, hblank: bool) {
        if self.usb.advance(ticks, self.ram.as_mut_slice()) {
            self.interrupts.latch(1 << 22);
        }
        self.interrupts
            .latch(self.timers.advance(ticks, ticks) as u32);
        if hblank {
            self.interrupts.latch(self.timers.hblank(true) as u32);
            self.timers.hblank(false);
        }
        for (i, r) in self.wide.iter_mut().enumerate() {
            let shift = [0, 3, 4, 8][(r[1] >> 13) as usize & 3];
            let elapsed = r[3].wrapping_add(ticks);
            r[3] = elapsed & ((1 << shift) - 1);
            let add = if i == 0 && r[1] & 256 != 0 {
                u32::from(hblank)
            } else {
                elapsed >> shift
            };
            let (count, overflow) = r[0].overflowing_add(add);
            if r[2].wrapping_sub(r[0]).wrapping_sub(1) < add {
                r[1] |= 1 << 11;
                if r[1] & 16 != 0 {
                    self.interrupts.latch(1 << (14 + i))
                }
                r[0] = if r[1] & 8 != 0 {
                    count.wrapping_sub(r[2])
                } else {
                    count
                }
            } else {
                r[0] = count
            }
            if overflow {
                r[1] |= 4096;
                if r[1] & 32 != 0 {
                    self.interrupts.latch(1 << (14 + i))
                }
            }
        }
        let batch = 32 * 768;
        self.audio_ticks += ticks;
        if self.audio_ticks >= batch || !self.private_audio() {
            self.mix_pending();
        }
    }
    pub fn advance(&mut self, ticks: u32, hblank: bool) {
        if !hblank && ticks < self.clock_limit {
            self.pending_ticks += ticks;
            self.clock_limit -= ticks;
            // MMIO (including an interrupt acknowledge) invalidates
            // clock_limit. Until then only a transfer can change DICR
            // or require the DMA line to be latched again.
            if self.dma_waiting() {
                return;
            }
        } else {
            let elapsed = std::mem::take(&mut self.pending_ticks) + ticks;
            self.clock(elapsed, hblank);
            self.clock_limit = self.clock_deadline();
        }
        // DMA still observes every grant and transfers only this slice's words.
        let reasons = self.cdvd.irq;
        for ch in [3, 4, 7, 9, 10, 11, 12] {
            if self.dma[ch][2] & 0x1000000 != 0 {
                self.transfer(ch, ticks)
            }
        }
        if self.cdvd.irq & !reasons != 0 {
            self.interrupts.latch(4)
        }
        self.dma_irq();
    }
    fn transfer(&mut self, ch: usize, ticks: u32) {
        let reg = &mut self.dma[ch];
        let ram = self.ram.as_mut_slice();
        let left = &mut self.left[ch];
        let chain = matches!(ch, 9 | 10);
        for _ in 0..ticks {
            if *left == 0 {
                if !chain || self.sif_tag[ch - 9] >> 31 != 0 {
                    break;
                }
                // SIF0 fetches an IOP tag followed by an optional EE destination
                // tag. SIF1 receives the destination tag from the EE stream.
                let tag = if ch == 9 {
                    let addr = reg[3] as usize & 0x1ffffc;
                    let data =
                        u128::from_le_bytes(core::array::from_fn(|n| ram[(addr + n) & 0x1fffff]));
                    let header = reg[2] & 0x100 != 0;
                    if header && !self.sif.to_ee.push(data >> 64) {
                        return;
                    }
                    reg[3] = reg[3].wrapping_add(if header { 16 } else { 8 }) & 0xffffff;
                    data
                } else {
                    let Some(tag) = self.sif.to_iop.pop() else {
                        return;
                    };
                    tag
                };
                self.sif_tag[ch - 9] = tag as u32;
                reg[0] = tag as u32 & 0xfffffc;
                *left = (tag >> 32) as u32 & 0xffffff;
                continue;
            }
            let at = reg[0] as usize & 0x1ffffc;
            let word = u32::from_le_bytes(ram[at..at + 4].try_into().unwrap());
            let mut count = 1;
            match ch {
                3 => {
                    let Some(v) = self.cdvd.pop() else { return };
                    ram[at..at + 4].copy_from_slice(&v.to_le_bytes())
                }
                4 | 7 => {
                    let c = usize::from(ch == 7);
                    if reg[2] & 1 != 0 {
                        if !self.spu.dma_ready(c) {
                            return;
                        }
                        self.spu.dma_write(c, word)
                    } else {
                        for i in [0, 2] {
                            let v = self.spu.read(1024 * c + 0x1ac);
                            ram[at + i..at + i + 2].copy_from_slice(&v.to_le_bytes())
                        }
                    }
                }
                9 | 10 => {
                    let mut buf = [0; 16];
                    let size = (*left).min(4) as usize * 4;
                    if ch == 9 {
                        for (i, b) in buf[..size].iter_mut().enumerate() {
                            *b = ram[(at + i) & 0x1fffff]
                        }
                        if !self.sif.to_ee.push(u128::from_le_bytes(buf)) {
                            return;
                        }
                    } else {
                        let Some(v) = self.sif.to_iop.pop() else {
                            return;
                        };
                        for (i, b) in v.to_le_bytes()[..size].iter().enumerate() {
                            ram[(at + i) & 0x1fffff] = *b
                        }
                        #[cfg(feature = "ps2-debug")]
                        if *left == 4
                            && let Some(output) = self.tty.as_mut()
                            && let Some(buf) = console_write(ram, at)
                        {
                            output.push(buf);
                        }
                        // ps2-debug: the first quadwords of each SIF RPC packet.
                        if super::debug_env("OBELISK_PS2_RPC") {
                            static LEFT: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            let w = |k: usize| (v >> (32 * k)) as u32;
                            if w(2) & 0xffff_fff0 == 0x8000_0000 {
                                LEFT.store(4, std::sync::atomic::Ordering::Relaxed);
                            }
                            if LEFT.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                                LEFT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                                eprintln!(
                                    "SIF1 {:#x}: {:08x} {:08x} {:08x} {:08x}",
                                    at,
                                    w(0),
                                    w(1),
                                    w(2),
                                    w(3)
                                );
                            }
                        }
                    }
                    count = size as u32 / 4
                }
                // Each SIO2 DMA block carries one transfer. The controller
                // skips sender padding and pads short replies.
                11 | 12 => {
                    let size = (reg[1].wrapping_sub(1) & 65535) + 1;
                    let pos = ((size - *left % size) % size * 4) as usize;
                    let block =
                        (((reg[1] >> 16).max(1) * size).saturating_sub(*left) / size) as usize;
                    let irq = if ch == 11 {
                        let Some(irq) = self.sio.dma_in(word.to_le_bytes(), block, pos) else {
                            return;
                        };
                        irq
                    } else {
                        let Some(v) = self.sio.dma_out(block, pos) else {
                            return;
                        };
                        ram[at..at + 4].copy_from_slice(&v);
                        self.sio.resume()
                    };
                    if irq {
                        self.interrupts.latch(1 << 17)
                    }
                }
                _ => return,
            }
            reg[0] = crate::devices::dma::advance_address(reg[0], reg[2], count as i32 * 4);
            *left -= count;
            if chain
                && *left == 0
                && self.sif_tag[ch - 9] & 0x40000000 != 0
                && self.dicr[1] & (1 << ch) != 0
            {
                self.dicr[1] |= 1 << (24 + ch - 7);
            }
        }
        if *left == 0 && (!chain || self.sif_tag[ch - 9] >> 31 != 0) {
            reg[2] &= !0x11000000;
            if ch == 3 {
                self.cdvd.finish_dma();
            }
            if matches!(ch, 4 | 7) {
                self.spu.dma_active(usize::from(ch == 7), false);
            }
            let bank = usize::from(ch > 6);
            let n = ch % 7;
            if self.dicr[bank] & (1 << (16 + n)) != 0 {
                self.dicr[bank] |= 1 << (24 + n);
            }
        }
    }
    fn dma_irq(&mut self) {
        let flags = (self.dicr[0] | self.dicr[1]) & 0x7f00_0000;
        if self.dicr[0] & 0x8000 != 0 || self.dicr[0] & 0x800000 != 0 && flags != 0 {
            self.dicr[0] |= 1 << 31;
            self.interrupts.latch(8);
        } else {
            self.dicr[0] &= !(1 << 31);
        }
    }
    /// Load `n` bytes from an I/O address.
    pub(super) fn load(&mut self, a: u32, n: usize) -> u32 {
        let mask = u32::MAX >> (32 - 8 * n);
        if word_register(a) {
            return (self.io(a & !3, None) >> (8 * (a & 3))) & mask;
        }
        let mut v = self.io(a, None);
        // The SPU2 is a 16-bit device. A word access covers two registers.
        if n == 4 && (0x1f900000..=0x1f9007ff).contains(&a) {
            v |= self.io(a + 2, None) << 16;
        }
        v & mask
    }
    /// Store the low `n` bytes of `v` to an I/O address.
    pub(super) fn store(&mut self, a: u32, n: usize, v: u32) {
        #[cfg(feature = "ps2-debug")]
        if matches!(
            a,
            0x1f9001b0 | 0x1f9005b0 | 0x1f8010c8 | 0x1f8010ca | 0x1f801508 | 0x1f80150a
        ) && super::debug_env("OBELISK_PS2_ADMA")
        {
            self.sync_clocks();
            let core = usize::from(matches!(a, 0x1f9005b0 | 0x1f801508 | 0x1f80150a));
            let [madr, bcr, ..] = self.dma[4 + 3 * core];
            eprintln!(
                "SPU2 core{core} {a:#x} <- {v:#x} madr={madr:#x} bcr={bcr:#x} queued={} capture={}",
                self.spu.debug_auto_words(core),
                self.spu.debug_capture()
            );
        }
        if word_register(a) {
            let shift = 8 * (a & 3);
            let lanes = (u32::MAX >> (32 - 8 * n)) << shift;
            self.access(a & !3, Some((v << shift, lanes)));
            return;
        }
        self.io(a, Some(v));
        if n == 4 && (0x1f900000..=0x1f9007ff).contains(&a) {
            self.io(a + 2, Some(v >> 16));
        }
    }
    pub(super) fn io(&mut self, a: u32, write: Option<u32>) -> u32 {
        self.access(a, write.map(|v| (v, u32::MAX)))
    }
    /// A write carries its value and the byte lanes it drives.
    fn access(&mut self, a: u32, write: Option<(u32, u32)>) -> u32 {
        // DMA programming, sound MMIO and IRQ acknowledgments must
        // see the exact current sample. Ordinary timer reads need not.
        if (0x1f801100..0x1f801130).contains(&a) || (0x1f801480..0x1f8014b0).contains(&a) {
            self.sync_timers();
        } else {
            self.sync_clocks();
        }
        let (v, lanes) = write.unwrap_or_default();
        let w = write.is_some();
        let merge = |old: u32| (old & !lanes) | (v & lanes);
        let reg = |dst: &mut u32| {
            if w {
                *dst = merge(*dst)
            }
            *dst
        };
        match a {
            CACHE_CONTROL => {
                if w {
                    // The two hardwired zero bits follow the R3000A BIU
                    // register in the PSX-SPX memory control description.
                    self.cache_control = merge(self.cache_control) & !CACHE_ZERO_BITS;
                    // Instruction cache tags, refills and latency are still
                    // absent even though the configuration survives a flush.
                    emu_common::probe::gap("IOP-cache-behavior", CACHE_CONTROL);
                }
                self.cache_control
            }
            0x1d000000..=0x1d00007f => {
                let n = a as usize >> 4 & 7;
                if w {
                    // The mailbox and BD6 hold a value. Flag and control
                    // writes set, clear or toggle only the driven bits.
                    let value = if matches!(n, 1 | 6) {
                        merge(self.sif.read(n, true))
                    } else {
                        v & lanes
                    };
                    self.sif.write(n, value, true)
                }
                self.sif.read(n, true)
            }
            0x1f402000..=0x1f40203f => {
                if w {
                    self.drive(|c| c.write(a & 63, v as u8));
                    0
                } else {
                    self.cdvd.read(a & 63) as u32
                }
            }
            // Expansion interface ready and IOP revision seen during ROM0 startup.
            0x1a000006 => 1,
            0x1f803204 => 0x20,
            0x1f801000..=0x1f801020 | 0x1f801400..=0x1f801420 if a & 3 == 0 => {
                // Preserve firmware configuration for read/modify/write.
                // Address decoding and device wait states are still fixed.
                if w {
                    let feature = match a {
                        0x1f801000 | 0x1f801004 | 0x1f801400..=0x1f801410 => "SSBUS-remap",
                        _ => "SSBUS-wait-states",
                    };
                    emu_common::probe::gap(feature, a);
                }
                let bank = (a >> 10 & 1) as usize;
                reg(&mut self.ssbus[bank][(a >> 2 & 15) as usize])
            }
            0x1f801460 | 0x1f801464 | 0x1f80146c => self.expansion.dev9(a - 0x1f801460, write),
            0x1f808400..=0x1f80847c if a & 3 == 0 => {
                let (value, edge) = self.expansion.ilink(a - 0x1f808400, write);
                if edge {
                    self.interrupts.latch(1 << 24);
                }
                value
            }
            0x1f801600..=0x1f801658 if a & 3 == 0 => {
                let (value, edge) = self.usb.access(a - 0x1f801600, write);
                if edge {
                    self.interrupts.latch(1 << 22);
                }
                value
            }
            0x1f801070 => {
                if w {
                    // Zero acknowledges a line. Undriven lanes keep theirs.
                    self.interrupts.ack(v | !lanes)
                }
                self.interrupts.status()
            }
            0x1f801074 => {
                if w {
                    self.interrupts.set_mask(merge(self.interrupts.mask()))
                }
                self.interrupts.mask()
            }
            0x1f801078 => {
                if w {
                    if lanes & 1 != 0 {
                        self.control = v & 1;
                    }
                    0
                } else {
                    std::mem::take(&mut self.control)
                }
            }
            0x1f801080..=0x1f8010ff | 0x1f801500..=0x1f80157f => {
                let bank = usize::from(a >= 0x1f801500);
                let n = a as usize >> 4 & 7;
                let r = a as usize >> 2 & 3;
                if n == 7 {
                    if r == 0 {
                        return reg(&mut self.dpcr[bank]);
                    }
                    if r > 1 {
                        return 0;
                    }
                    if w {
                        // Flags clear where a driven lane writes 1.
                        let flags = self.dicr[bank] & !(v & lanes) & 0x7f000000;
                        self.dicr[bank] = flags | (merge(self.dicr[bank]) & 0xffffff);
                        self.dma_irq();
                    }
                    return self.dicr[bank];
                }
                let ch = bank * 7 + n;
                if ch >= 13 {
                    return 0;
                }
                let channel = &mut self.dma[ch];
                // libsd cancels a running block transfer by clearing STR.
                // No more words will reach transfer(), so retire SPU2's
                // busy indication here without raising a completion IRQ.
                if w && r == 2
                    && matches!(ch, 4 | 7)
                    && lanes & 0x1000000 != 0
                    && (channel[2] ^ v) & 0x1000000 != 0
                {
                    self.spu
                        .dma_active(usize::from(ch == 7), v & 0x1000000 != 0);
                }
                if w && r == 2 && v & lanes & 0x1000000 != 0 {
                    let b = channel[1];
                    if matches!(ch, 9 | 10) {
                        self.left[ch] = 0;
                        self.sif_tag[ch - 9] = 0;
                    } else {
                        let size = ((b.wrapping_sub(1)) & 65535) + 1;
                        self.left[ch] = if merge(channel[2]) & 0x600 == 0x200 {
                            size * (b >> 16).max(1)
                        } else {
                            size
                        };
                        // ps2-debug: SIO2 and CDVD DMA starts.
                        if (ch == 11 || ch == 12) && super::debug_env("OBELISK_PS2_CARD") {
                            let at = channel[0] as usize & 0x1ffffc;
                            eprintln!(
                                "IOP ch{ch} start madr={:#x} bcr={:#x} chcr={:#x} words={} data={:02x?}",
                                channel[0],
                                b,
                                merge(channel[2]),
                                self.left[ch],
                                &self.ram.as_slice()[at..at + 16]
                            );
                            if ch == 11 && b >> 16 > 1 {
                                for k in 0..(b >> 16) as usize {
                                    eprintln!(
                                        "  block {k}: {:02x?} desc={:#x}",
                                        &self.ram.as_slice()[at + 144 * k..at + 144 * k + 8],
                                        self.sio.debug_desc(k)
                                    );
                                }
                            }
                        }
                        if ch == 3 && super::debug_env("OBELISK_PS2_TRACE") {
                            eprintln!(
                                "IOP ch3 start madr={:#x} bcr={:#x} chcr={:#x} words={}",
                                channel[0],
                                b,
                                merge(channel[2]),
                                self.left[ch]
                            );
                        }
                    }
                }
                reg(&mut channel[r])
            }
            0x1f801100..=0x1f80112b => {
                let id = a as usize >> 4 & 3;
                let r = match a & 12 {
                    0 => TimerReg::Count,
                    4 => TimerReg::Mode,
                    _ => TimerReg::Target,
                };
                if w {
                    self.interrupts
                        .latch(self.timers.write(id, r, v as u16) as u32);
                    0
                } else {
                    self.timers.read(id, r) as u32
                }
            }
            0x1f801480..=0x1f8014ab => {
                let index = a as usize >> 2 & 3;
                let slot = &mut self.wide[a as usize >> 4 & 3][index];
                let value = reg(slot);
                if !w && index == 1 {
                    // A mode read consumes the target and overflow flags.
                    // Replaying an old overflow advances the kernel's high
                    // clock word again and expires newly scheduled alarms.
                    *slot &= !0x1800;
                }
                value
            }
            0x1f808200..=0x1f808280 => {
                if w {
                    if self.sio.write_masked(a as usize & 255, v, lanes) {
                        self.interrupts.latch(1 << 17)
                    }
                    0
                } else {
                    let value = self.sio.read(a as usize & 255);
                    if a == 0x1f808264 && self.sio.resume() {
                        self.interrupts.latch(1 << 17)
                    }
                    value
                }
            }
            0x1f900000..=0x1f9007ff => {
                if w {
                    self.spu.write(a as usize, v as u16);
                    0
                } else {
                    self.spu.read(a as usize) as u32
                }
            }
            _ => {
                if matches!(a, 0x1a000000..=0x1a00ffff | 0x1f801000..=0x1f809fff) {
                    emu_common::probe::register(a, w);
                } else {
                    emu_common::probe::gap(
                        if w {
                            "IOP-unmapped-write"
                        } else {
                            "IOP-unmapped-read"
                        },
                        a,
                    );
                }
                0
            }
        }
    }
}
/// With UNDO, every RAM word is logged before the processor may change it.
pub(super) struct IopBus<'a, const UNDO: bool = false>(pub &'a mut Iop, pub &'a Rom);
impl<const UNDO: bool> IopBus<'_, UNDO> {
    fn log(&mut self, a: u32) {
        if UNDO && a & 0x1fffffff < 0x800000 {
            let at = a & 0x1ffffc;
            let old = &self.0.ram.as_slice()[at as usize..][..4];
            let old = u32::from_le_bytes(old.try_into().unwrap());
            self.0.undo.push((at, old));
        }
    }
    fn bytes(&self, addr: u32) -> Option<&[u8]> {
        let a = addr & 0x1fff_ffff;
        match a {
            0..=0x7fffff => Some(&self.0.ram.as_slice()[a as usize & 0x1fffff..]),
            0x1f800000..=0x1f8003ff => Some(&self.0.scratch[a as usize & 1023..]),
            0x1e000000..=0x1e47ffff | 0x1fc00000.. if addr & !3 != CACHE_CONTROL => self.1.read(a),
            _ => None,
        }
    }
}
impl<const UNDO: bool> PlainMemory for IopBus<'_, UNDO> {
    fn instruction(&self, pc: u32) -> Option<u32> {
        Some(u32::from_le_bytes(
            self.bytes(pc)?.get(..4)?.try_into().ok()?,
        ))
    }
    fn is_ram(&self, a: u32) -> bool {
        a & 0x1fffffff < 0x800000
    }
    fn ram_word_mut(&mut self, a: u32) -> Option<&mut [u8; 4]> {
        if !self.is_ram(a) {
            return None;
        }
        self.log(a);
        (&mut self.0.ram.as_mut_slice()[a as usize & 0x1ffffc..][..4])
            .try_into()
            .ok()
    }
}
impl<const UNDO: bool> Bus for IopBus<'_, UNDO> {
    fn fetch32(&mut self, a: u32) -> Result<u32, BusFault> {
        self.instruction(a).ok_or_else(|| {
            emu_common::probe::gap("IOP-unmapped-fetch", a);
            BusFault::Unmapped
        })
    }
    fn read(&mut self, a: u32, w: Width) -> Result<u32, BusFault> {
        let n = width(w);
        if let Some(bytes) = self.bytes(a) {
            let mut v = [0; 4];
            v[..n].copy_from_slice(bytes.get(..n).ok_or(BusFault::Unmapped)?);
            return Ok(u32::from_le_bytes(v));
        }
        let phys = mmio_address(a);
        if matches!(phys, 0x1e000000..=0x1e07ffff | 0x1e400000..=0x1e47ffff) {
            // Firmware scans for a ROM directory every 16 bytes. A
            // missing bank is one observation, not thousands of devices.
            emu_common::probe::gap("IOP-ROM-unbacked", phys & !0x7ffff);
            return Ok(0);
        }
        if (0x1f402000..=0x1f40203f).contains(&phys) {
            let mut v = [0; 4];
            for (i, dst) in v[..n].iter_mut().enumerate() {
                *dst = self.0.cdvd.read((phys + i as u32) & 63);
            }
            return Ok(u32::from_le_bytes(v));
        }
        Ok(self.0.load(phys, n))
    }
    fn write(&mut self, addr: u32, w: Width, v: u32) -> Result<(), BusFault> {
        let a = addr & 0x1fff_ffff;
        if (0x1f402000..=0x1f40203f).contains(&a) {
            self.0.drive(|c| {
                for (i, &b) in v.to_le_bytes()[..width(w)].iter().enumerate() {
                    c.write((a + i as u32) & 63, b);
                }
            });
            return Ok(());
        }
        self.log(a);
        let dst = match a {
            0..=0x7fffff => &mut self.0.ram.as_mut_slice()[a as usize & 0x1fffff..],
            0x1f800000..=0x1f8003ff => &mut self.0.scratch[a as usize & 1023..],
            _ => {
                self.0.store(mmio_address(addr), width(w), v);
                return Ok(());
            }
        };
        dst.get_mut(..width(w))
            .ok_or(BusFault::Unmapped)?
            .copy_from_slice(&v.to_le_bytes()[..width(w)]);
        Ok(())
    }
    fn write_masked32(&mut self, a: u32, v: u32, mask: u8) -> Result<(), BusFault> {
        for i in 0..4 {
            if mask & (1 << i) != 0 {
                self.write(a + i, Width::Byte, (v >> (i * 8)) & 255)?
            }
        }
        Ok(())
    }
    fn isolated_store(&mut self, _: u32) -> Result<(), BusFault> {
        Ok(())
    }
}
/// 32-bit IOP registers. The IOP drives byte enables, so a narrow access
/// selects lanes of the containing word. libsd, for one, stores the DMA
/// block count alone with SH to BCR + 2.
fn word_register(a: u32) -> bool {
    matches!(
        a,
        CACHE_CONTROL..=CACHE_LAST
            | 0x1d000000..=0x1d00007f
            | 0x1f801000..=0x1f801023
            | 0x1f801400..=0x1f801423
            | 0x1f801070..=0x1f80107f
            | 0x1f801080..=0x1f8010ff
            | 0x1f801480..=0x1f8014af
            | 0x1f801500..=0x1f80157f
            | 0x1f801460..=0x1f801467
            | 0x1f80146c..=0x1f80146f
            | 0x1f808200..=0x1f80825f
            | 0x1f808268..=0x1f808283
            | 0x1f808400..=0x1f80847f
            | 0x1f801600..=0x1f80165b
    )
}
fn width(w: Width) -> usize {
    match w {
        Width::Byte => 1,
        Width::Half => 2,
        Width::Word => 4,
    }
}

#[test]
fn bidirectional_sif_dma_and_master_interrupt_gate() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    let payload = 0x1234567811111111_fedcba9800000000u128;
    // Arm SIF0 first. There is no tag to consume yet.
    b.dmac.reg(0xc000, Some(0x184));
    b.service_dma(16);
    assert_ne!(b.dmac.reg(0xc000, None) & 256, 0);
    let tag = 0x00000200_70000001_00000004_80000100u128;
    b.iop.ram.as_mut_slice()[..16].copy_from_slice(&tag.to_le_bytes());
    b.iop.ram.as_mut_slice()[256..272].copy_from_slice(&payload.to_le_bytes());
    b.iop.io(0x1f801574, Some(1 << 18));
    b.iop.io(0x1f801074, Some(8));
    b.iop.io(0x1f801528, Some(0x1000701));
    b.iop.advance(16, false);
    b.service_dma(16);
    assert_eq!(&b.ram.as_slice()[512..528], &payload.to_le_bytes());
    assert_eq!(b.iop.io(0x1f801574, None), 1 << 18 | 1 << 26);
    assert_eq!(b.iop.io(0x1f801578, None), 0);
    assert_eq!(b.iop.interrupts.status() & 8, 0);
    b.iop.io(0x1f8010f4, Some(1 << 23));
    assert_eq!(b.iop.io(0x1f8010f4, None), 1 << 31 | 1 << 23);
    assert!(!b.iop.irq());
    b.iop.io(0x1f801078, Some(1));
    assert!(b.iop.irq());
    assert_eq!(b.iop.io(0x1f801078, None), 1);
    assert!(!b.iop.irq());
    b.iop.io(0x1f801574, Some(1 << 26 | 1 << 18));
    assert_eq!(b.iop.io(0x1f8010f4, None), 1 << 23);
    // Send the response in an END chain with its IOP tag in the upper half.
    let tag = 0x00000004_80000300_00000000_70000001u128;
    b.ram.as_mut_slice()[496..512].copy_from_slice(&tag.to_le_bytes());
    b.dmac.reg(0xc430, Some(496));
    b.dmac.reg(0xc400, Some(0x145));
    b.iop.io(0x1f801538, Some(0x41000300));
    b.iop.advance(16, false);
    assert_ne!(b.iop.dma[10][2] & 0x1000000, 0);
    assert!(b.iop.quiet_ticks() >= 2);
    b.service_dma(16);
    assert!(b.iop.quiet_ticks() < 2);
    b.iop.advance(16, false);
    assert_eq!(&b.iop.ram.as_slice()[768..784], &payload.to_le_bytes());
    assert_eq!(b.iop.dma[10][2] & 0x1000000, 0);
    b.iop.sif.write(3, 0x70000, true);
    b.iop.sif.write(4, 0x10000, false);
    assert_eq!(b.iop.sif.read(3, false), 0);
    assert!(b.iop.sif.reset);
}

#[test]
fn wide_timer_events_are_consumed_by_one_mode_read() {
    let mut iop = Iop::new(0).unwrap();
    for base in [0x1f801480, 0x1f801490, 0x1f8014a0] {
        iop.store(base + 4, 4, 0x70);
        iop.store(base + 8, 4, 3);
        iop.store(base, 4, u32::MAX - 1);
        iop.advance(2, false);
        assert_eq!(iop.load(base, 4), 0);
        assert_eq!(iop.load(base + 4, 2), 0x1070);
        assert_eq!(iop.load(base + 4, 4), 0x70);
        iop.advance(3, false);
        assert_eq!(iop.load(base + 8, 4), 3);
        assert_eq!(iop.load(base + 4, 4), 0x870);
        assert_eq!(iop.load(base + 4, 4), 0x70);
        iop.store(base, 4, u32::MAX);
        iop.advance(5, false);
        assert_eq!(iop.load(base + 4, 4), 0x1870);
        assert_eq!(iop.load(base + 4, 4), 0x70);
    }
}

#[test]
fn spu_dma_status_tracks_each_channel() {
    let mut iop = Iop::new(0).unwrap();
    for (dma, stat) in [(0x1f8010c0, 0x344), (0x1f801500, 0x744)] {
        iop.io(dma + 4, Some(8));
        iop.io(dma + 8, Some(0x01000001));
        iop.advance(7, false);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x400);
        iop.advance(1, false);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x80);
        assert_eq!(iop.io(dma + 8, None) & 0x1000000, 0);
    }
}

#[test]
fn cancelling_spu_dma_releases_the_selected_core_without_completion() {
    let mut iop = Iop::new(0).unwrap();
    for (dma, stat, bank, bit) in [(0x1f8010c0, 0x344, 0, 4), (0x1f801500, 0x744, 1, 0)] {
        iop.dicr[bank] = 1 << (16 + bit);
        iop.store(dma + 4, 4, 0x1000010);
        iop.store(dma + 8, 4, 0x01000201);
        iop.advance(8, false);
        iop.store(dma + 8, 2, 0x201);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x400);
        let address = iop.load(dma, 4);
        iop.store(dma + 10, 2, 0);
        iop.advance(512, false);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x80);
        assert_eq!(iop.load(dma, 4), address);
        assert_eq!(iop.dicr[bank] & (1 << (24 + bit)), 0);
        iop.store(dma + 8, 4, 0x01000201);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x400);
        iop.store(dma + 8, 4, 0x201);
        assert_eq!(iop.spu.read(stat) & 0x480, 0x80);
    }
}

#[test]
fn narrow_register_accesses_drive_only_their_byte_lanes() {
    let mut iop = Iop::new(0).unwrap();
    // libsd stores the block count alone with SH to BCR + 2.
    iop.store(0x1f8010c4, 4, 0x0001_0010);
    iop.store(0x1f8010c6, 2, 0x20);
    assert_eq!(iop.load(0x1f8010c4, 4), 0x0020_0010);
    assert_eq!(iop.load(0x1f8010c6, 2), 0x20);
    assert_eq!(iop.load(0x1f8010c4, 2), 0x10);
    // A byte store acknowledges only the lines in its lane.
    iop.interrupts.latch(1 << 9 | 1 << 3);
    iop.store(0x1f801070, 1, 0);
    assert_eq!(iop.interrupts.status(), 1 << 9);
    iop.store(0x1f801074, 4, 0x0108);
    iop.store(0x1f801075, 1, 0x02);
    assert_eq!(iop.interrupts.mask(), 0x0208);
    // A store to the upper half of DICR clears the flags it writes as 1
    // and keeps the rest. A store to the lower half clears none.
    iop.store(0x1f8010f4, 4, 1 << 23 | 1 << 20);
    iop.dicr[0] |= 1 << 28 | 1 << 26;
    iop.store(0x1f8010f4, 1, 0);
    assert_eq!(iop.dicr[0] & 0x7f00_0000, 1 << 28 | 1 << 26);
    iop.store(0x1f8010f6, 2, 0x1090);
    assert_eq!(
        iop.load(0x1f8010f4, 4),
        1 << 31 | 1 << 26 | 1 << 23 | 1 << 20
    );
    assert_ne!(iop.interrupts.status() & 8, 0);
}

#[test]
fn auto_dma_channel_waits_for_half_of_the_buffer_to_play() {
    let mut iop = Iop::new(0).unwrap();
    iop.store(0x1f9001b0, 2, 1);
    iop.store(0x1f8010f4, 4, 1 << 23 | 1 << 20);
    // Two blocks of 256 left and 256 right samples fill the buffer at once.
    iop.store(0x1f8010c4, 4, 32 << 16 | 16);
    iop.store(0x1f8010c8, 4, 0x0100_0201);
    iop.advance(512, false);
    assert_eq!(iop.load(0x1f8010c8, 4) & 0x0100_0000, 0);
    iop.store(0x1f8010f4, 4, 1 << 28 | 1 << 23 | 1 << 20);
    // The third block waits until one block has played out.
    iop.store(0x1f8010c4, 4, 16 << 16 | 16);
    iop.store(0x1f8010c8, 4, 0x0100_0201);
    iop.advance(255 * 768, false);
    assert_ne!(iop.load(0x1f8010c8, 4) & 0x0100_0000, 0);
    assert_eq!(iop.load(0x1f8010f4, 4) & 1 << 28, 0);
    iop.advance(768, false);
    assert_eq!(iop.load(0x1f8010c8, 4) & 0x0100_0000, 0);
    assert_ne!(iop.load(0x1f8010f4, 4) & 1 << 28, 0);
}

#[test]
fn pad_reply_survives_start_between_sio2_dma_channels() {
    let mut iop = Iop::new(0).unwrap();
    iop.sio
        .input(0, Some(crate::ps1::Controller::Digital), 1 << 14, [128; 4]);
    iop.io(0x1f808268, Some(0x3bc));
    iop.io(0x1f808200, Some(0x00140540));
    iop.ram.as_mut_slice()[..8].copy_from_slice(&[1, 0x42, 0, 0, 0, 0, 0, 0]);
    iop.io(0x1f801544, Some(0x10002));
    iop.io(0x1f801548, Some(0x01000201));
    iop.advance(2, false);
    assert_eq!(iop.interrupts.status() & (1 << 17), 0);
    iop.io(0x1f808268, Some(0x3bd));
    assert_ne!(iop.interrupts.status() & (1 << 17), 0);
    assert_eq!(iop.io(0x1f80826c, None), 0x1100);
    iop.io(0x1f801550, Some(0x80));
    iop.io(0x1f801554, Some(0x10002));
    iop.io(0x1f801558, Some(0x41000200));
    iop.advance(2, false);
    assert_eq!(
        &iop.ram.as_slice()[0x80..0x85],
        &[0xff, 0x41, 0x5a, 0xff, 0xbf]
    );
}

#[test]
fn card_dma_blocks_carry_one_transfer_and_complete_after_start() {
    let mut iop = Iop::new(0).unwrap();
    // sio2man queues one transfer per 144-byte block: set address, then
    // the terminator, both to the card socket of pad 0.
    iop.io(0x1f808268, Some(0x3bc));
    iop.io(0x1f808200, Some(0x0024_0972));
    iop.io(0x1f808204, Some(0x0010_0472));
    let ram = iop.ram.as_mut_slice();
    ram[..9].copy_from_slice(&[0x81, 0x23, 0, 0, 0, 0, 0, 0, 0]);
    ram[9..144].fill(0xee);
    ram[144..148].copy_from_slice(&[0x81, 0x81, 0, 0]);
    iop.io(0x1f801544, Some(0x20024));
    iop.io(0x1f801548, Some(0x01000201));
    // Transmit DMA runs ahead of START, which must keep its transfers.
    iop.advance(20, false);
    iop.io(0x1f801550, Some(0x400));
    iop.io(0x1f801554, Some(0x20024));
    iop.io(0x1f801558, Some(0x41000200));
    iop.io(0x1f808268, Some(0x3bd));
    assert_eq!(iop.interrupts.status() & (1 << 17), 0);
    iop.advance(100, false);
    assert_ne!(iop.interrupts.status() & (1 << 17), 0);
    let ram = iop.ram.as_slice();
    assert_eq!(
        &ram[0x400..0x409],
        &[255, 255, 255, 255, 255, 255, 255, 0x2b, 0x55]
    );
    assert!(ram[0x409..0x490].iter().all(|&b| b == 0));
    assert_eq!(&ram[0x490..0x494], &[255, 255, 0x2b, 0x55]);
}

#[test]
fn drive_interrupts_latch_once_per_newly_raised_reason() {
    let rom = super::firmware::Rom::new().unwrap();
    let mut iop = Iop::new(Medium {
        kind: 0x14,
        leadout: 500_000,
        track_count: 1,
        ..Medium::EMPTY
    })
    .unwrap();
    let mut bus = IopBus::<false>(&mut iop, &rom);
    // NOP completes at once.
    bus.write(0x1f402004, Width::Byte, 0).unwrap();
    assert_ne!(bus.0.interrupts.status() & 4, 0);
    bus.0.interrupts.ack(0);
    // CDVDMAN's handler, called after I_STAT is acknowledged, may issue the
    // next command from its callback before acknowledging the reason.
    for p in [16, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0] {
        bus.write(0x1f402005, Width::Byte, p).unwrap();
    }
    bus.write(0x1f402004, Width::Byte, 8).unwrap();
    bus.0.advance(64, false);
    assert_eq!(bus.0.interrupts.status() & 4, 0);
    bus.write(0x1f402008, Width::Byte, 2).unwrap();
    assert_eq!(bus.0.interrupts.status() & 4, 0);
    // The next reason raised interrupts again.
    bus.write(0x1f402004, Width::Byte, 0).unwrap();
    assert_ne!(bus.0.interrupts.status() & 4, 0);
}

#[test]
fn iop_bus_serves_word_key_reads_and_completes_1024_byte_toc_dma() {
    let rom = super::firmware::Rom::new().unwrap();
    let mut iop = Iop::new(Medium {
        kind: 0x14,
        serial_letters: *b"SCES",
        serial_number: 51844,
        leadout: 500_000,
        track_count: 1,
        ..Medium::EMPTY
    })
    .unwrap();
    {
        let mut bus = IopBus::<false>(&mut iop, &rom);
        for p in [0, 0, 0, 75, 0, 0, 0] {
            bus.write(0x1f402005, Width::Byte, p).unwrap();
        }
        bus.write(0x1f402004, Width::Byte, 0x0c).unwrap();
        assert_eq!(
            bus.read(0x1f402020, Width::Word).unwrap(),
            u32::from_le_bytes([0xb2, 0x69, 0x71, 0x38])
        );
        bus.write(0x1f402008, Width::Byte, 0xff).unwrap();
    }
    iop.interrupts.ack(0);
    // Program DMA3 for 1024 bytes (256 words) and trigger GetTOC (0x09).
    iop.io(0x1f8010b0, Some(0x400));
    iop.io(0x1f8010b4, Some(0x0001_0100));
    iop.io(0x1f8010b8, Some(0x0100_0000));
    iop.cdvd.write(4, 9);
    iop.advance(300, false);
    assert_eq!(iop.io(0x1f8010b8, None) & 0x0100_0000, 0);
    assert_eq!(iop.cdvd.read(8) & 2, 2);
    assert_ne!(iop.interrupts.status() & 4, 0);
    assert_eq!(
        &iop.ram.as_slice()[0x400..0x406],
        &[0x04, 0x02, 0xf2, 0x00, 0x86, 0x72]
    );
}

#[test]
fn batched_clocks_match_each_grant_at_irqs_and_register_reads() {
    use emu_common::state::{State, Stream};
    let mut reference = Iop::new(0).unwrap();
    let mut batched = Iop::new(0).unwrap();
    for iop in [&mut reference, &mut batched] {
        // Dot, horizontal blank and divided system clocks, with pulse
        // and toggle IRQs. Wide timers also cover overflow and a reset.
        for (base, mode, target) in [
            (0x1f801100, 0x158, 71),
            (0x1f801110, 0x1d8, 3),
            (0x1f801120, 0x2d8, 11),
            (0x1f801480, 0x118, 4),
            (0x1f801490, 0x2038, 13),
            (0x1f8014a0, 0x6018, 7),
        ] {
            iop.store(base + 8, 4, target);
            iop.store(base + 4, 4, mode);
        }
        iop.store(0x1f801490, 4, u32::MAX - 11);
        // Interrupt on the third dry left sample.
        iop.store(0x1f90019e, 2, 0x1002);
        iop.store(0x1f90019a, 2, 64);
    }
    let mut seen = 0;
    for n in 0..4096 {
        let ticks = [1, 2, 1, 11, 3, 29, 5][n % 7];
        let blank = n % 113 == 112;
        reference.clock(ticks, blank);
        batched.advance(ticks, blank);
        let status = reference.interrupts.status();
        assert_eq!(batched.interrupts.status(), status, "grant {n}");
        if status != 0 {
            seen |= status;
            for iop in [&mut reference, &mut batched] {
                iop.store(0x1f801070, 4, 0);
            }
        }
        if n % 41 == 40 {
            for addr in [0x1f801100, 0x1f801114, 0x1f801120, 0x1f801490, 0x1f8014a4] {
                assert_eq!(batched.load(addr, 4), reference.load(addr, 4));
            }
        }
    }
    assert_eq!(seen & 0x1c200, 0x1c200);
    batched.sync_clocks();
    assert_eq!(batched.wide, reference.wide);
    assert_eq!(
        batched.spu.ticks_to_sample(),
        reference.spu.ticks_to_sample()
    );
    let counters = |iop: &mut Iop| {
        let mut bytes = [0; 128];
        iop.timers.state(&mut Stream::Write(&mut bytes)).unwrap();
        bytes
    };
    assert_eq!(counters(&mut batched), counters(&mut reference));
}

#[test]
fn both_auto_dma_writers_can_wait_only_until_the_sample_edge() {
    for (core, base) in [(0, 0x1f8010c0), (1, 0x1f801500)] {
        let mut iop = Iop::new(0).unwrap();
        let ch = 4 + core * 3;
        iop.store(0x1f9001b0 + 1024 * core as u32, 2, 1 << core);
        iop.store(base + 4, 4, 48 << 16 | 16);
        iop.store(base + 8, 4, 0x0100_0201);
        iop.advance(511, false);
        assert!(iop.quiet_ticks() < 1);
        iop.advance(1, false);
        iop.advance(255 * 768 - 512, false);
        assert!(iop.quiet_ticks() >= 767);
        assert!(iop.quiet_ticks() < 768);
        iop.advance(767, false);
        assert_eq!(iop.left[ch], 256);
        assert!(iop.quiet_ticks() < 1);
        iop.advance(1, false);
        assert_eq!(iop.left[ch], 255);
        assert!(iop.quiet_ticks() < 1);
    }
}

#[test]
fn a_forced_dma_interrupt_relatches_after_acknowledge() {
    let mut iop = Iop::new(0).unwrap();
    iop.store(0x1f801074, 4, 8);
    iop.store(0x1f801078, 4, 1);
    iop.store(0x1f8010f4, 4, 0x8000);
    iop.advance(1, false);
    assert!(iop.irq());
    // The line stays high until the processor acknowledges it.
    assert!(iop.quiet_ticks() > 1);
    iop.store(0x1f801070, 4, !8);
    assert!(!iop.irq());
    assert!(iop.quiet_ticks() < 1);
    iop.advance(1, false);
    assert!(iop.irq());
}

#[test]
fn blocked_auto_dma_resumes_on_the_sample_and_raises_irq_next_grant() {
    let mut iop = Iop::new(0).unwrap();
    iop.store(0x1f9001b0, 2, 1);
    iop.store(0x1f8010c4, 4, 48 << 16 | 16);
    iop.store(0x1f8010c8, 4, 0x0100_0201);
    iop.advance(512, false);
    assert_eq!(iop.left[4], 256);
    iop.store(0x1f90019e, 2, 0x2000);
    iop.store(0x1f90019a, 2, 64);
    iop.advance(255 * 768 - 512, false);
    iop.advance(767, false);
    assert_eq!(iop.pending_ticks, 767);
    assert_eq!(iop.left[4], 256);
    iop.advance(1, false);
    assert_eq!(iop.left[4], 255);
    assert_eq!(iop.interrupts.status() & (1 << 9), 0);
    iop.advance(1, false);
    assert_eq!(iop.left[4], 254);
    assert_ne!(iop.interrupts.status() & (1 << 9), 0);
}

#[test]
fn wide_timers_keep_fractional_ticks_across_bursts() {
    let mut iop = Iop::new(0).unwrap();
    for (mode, div) in [(0, 1), (1, 8), (2, 16), (3, 256)] {
        iop.wide[1] = [0, mode << 13, 0, 0];
        let mut elapsed = 0;
        for ticks in [1, 3, 7, 29, 223, 257] {
            elapsed += ticks;
            iop.advance(ticks, false);
            iop.sync_clocks();
            assert_eq!(iop.wide[1][0], elapsed / div);
            assert_eq!(iop.wide[1][3], elapsed % div);
        }
    }
}

#[test]
fn private_audio_flushes_before_sound_dma_and_irq_programming() {
    let mut iop = Iop::new(0).unwrap();
    iop.advance(1, false);
    iop.advance(768 * 16 + 2, true);
    assert_eq!(iop.audio_ticks, 768 * 16 + 3);
    iop.store(0x1f90019a, 2, 64);
    assert_eq!(iop.audio_ticks, 0);
    assert_eq!(iop.spu.ticks_to_sample(), 765);
    iop.advance(1, false);
    assert!(iop.quiet_ticks() < 764);
    iop.store(0x1f90019a, 2, 0);
    iop.advance(768, true);
    iop.store(0x1f8010c8, 4, 0x0100_0201);
    assert_eq!(iop.audio_ticks, 0);
}

/// Observe a PS2SDK FILEIO write after the last quadword of its RPC
/// request has arrived in IOP RAM. Observe stdout only. IOMAN may allocate handle 2 to a file.
/// This is passive. The ROM still processes and replies to the request.
#[cfg(feature = "ps2-debug")]
fn console_write(ram: &[u8], last: usize) -> Option<(u32, u32)> {
    let words =
        |at: usize| -> Option<u32> { Some(u32::from_le_bytes(*ram.get(at..)?.first_chunk()?)) };
    let packet = last.checked_sub(48)?;
    if words(packet)? & 255 != 64 || words(packet + 8)? != 0x8000000a || words(packet + 32)? != 3 {
        return None;
    }
    let server = words(packet + 52)? as usize;
    if words(server)? != 0x80000001 {
        return None;
    }
    let buf = words(server + 8)? as usize;
    if words(buf)? != 1 {
        return None;
    }
    Some((words(buf + 4)? & 0x1fffffff, words(buf + 8)?))
}

/// Keep guest bytes separate from host diagnostics and terminal controls.
#[cfg(feature = "ps2-debug")]
pub(super) fn print_tty(data: &[u8]) {
    use std::fmt::Write;
    for chunk in data.chunks(512) {
        let mut line = String::with_capacity(chunk.len() * 2);
        for byte in chunk {
            let _ = write!(line, "{byte:02x}");
        }
        eprintln!("ps2-tty {line}");
    }
}

#[cfg(all(test, feature = "ps2-debug"))]
#[test]
fn console_trace_requires_fileio_write_and_a_console_descriptor() {
    let mut ram = [0u8; 160];
    for (offset, value) in [
        (0, 64u32),
        (8, 0x8000000a),
        (32, 3),
        (52, 64),
        (64, 0x80000001),
        (72, 128),
        (128, 1),
        (132, 0x20000040),
        (136, 100),
    ] {
        ram[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(console_write(&ram, 48), Some((64, 100)));
    // With ROM0 FILEIO the first card file can be assigned handle 2.
    ram[128] = 2;
    assert_eq!(console_write(&ram, 48), None);
    ram[128] = 1;
    assert_eq!(console_write(&ram, 47), None);
    for len in 0..140 {
        assert_eq!(console_write(&ram[..len], 48), None);
    }
    for offset in [0, 8, 32, 52, 64, 72, 128] {
        ram[offset] ^= 0x80;
        assert_eq!(console_write(&ram, 48), None);
        ram[offset] ^= 0x80;
    }
}

#[test]
fn usb_ohci_register_lanes_reset_and_empty_root_hub() {
    let mut iop = Iop::new(0).unwrap();
    let base = 0x1f801600;
    assert_eq!(iop.load(base, 4) & 255, 0x10);
    assert_eq!(iop.load(base + 0x48, 1), 2);
    for port in [0x54, 0x58] {
        assert_eq!(iop.load(base + port, 4) & 1, 0);
        iop.store(base + port, 4, 1 << 8);
        assert_eq!(iop.load(base + port, 4) & 0x101, 0x100);
    }
    iop.store(base + 0x18, 4, 0x1234);
    iop.store(base + 0x1a, 1, 0x1e);
    assert_eq!(iop.load(base + 0x18, 4), 0x1e1200);
    iop.store(base + 0x13, 1, 0x80);
    iop.store(base + 0x10, 1, 0x24);
    iop.store(base + 0x14, 1, 4);
    assert_eq!(iop.load(base + 0x10, 4), 0x80000020);
    iop.store(base + 8, 4, 1);
    assert_eq!(iop.load(base + 8, 4) & 1, 0);
    assert_eq!(iop.load(base + 0x10, 4), 0);
    assert_eq!(iop.load(base + 0x18, 4), 0);
}

#[test]
fn usb_ohci_frame_number_dma_and_irq_bound_iop_run_ahead() {
    let mut iop = Iop::new(0).unwrap();
    let base = 0x1f801600;
    let frame =
        |iop: &Iop| u16::from_le_bytes(iop.ram.as_slice()[0x180..0x182].try_into().unwrap());
    iop.store(base + 0x18, 4, 0x100);
    iop.store(base + 0x34, 4, 11999);
    iop.store(base + 0x10, 4, 0x80000004);
    iop.store(base + 4, 4, 2 << 6);
    for _ in 0..48 {
        iop.advance(768, false);
    }
    assert_eq!(iop.load(base + 0x3c, 4), 1);
    assert_eq!(frame(&iop), 1);
    assert_eq!(iop.interrupts.status() & (1 << 22), 1 << 22);
    iop.store(base + 0x0c, 4, 4);
    iop.store(0x1f801070, 4, !(1 << 22));
    for _ in 0..47 {
        iop.advance(768, false);
    }
    iop.advance(767, false);
    assert_eq!(iop.quiet_ticks(), 0);
    assert_eq!(iop.interrupts.status() & (1 << 22), 0);
    assert_eq!(frame(&iop), 1);
    iop.advance(1, false);
    assert_eq!(frame(&iop), 2);
    assert_eq!(iop.interrupts.status() & (1 << 22), 1 << 22);
    // Suspend leaves the USB frame counter alone.
    iop.store(base + 4, 4, 3 << 6);
    for _ in 0..48 {
        iop.advance(768, false);
    }
    assert_eq!(iop.load(base + 0x3c, 4), 2);
}

#[test]
fn expansion_dev9_empty_bay_detect_and_power_lanes() {
    let mut iop = Iop::new(0).unwrap();
    let base = 0x1f801460;
    assert_eq!(iop.load(base + 14, 2) & 0xf0, 0x30);
    assert_eq!(iop.load(base + 2, 2) & 1, 1);
    iop.store(base + 12, 2, 5);
    assert_eq!(iop.load(base + 12, 4), 0x00300005);
    iop.store(base + 14, 1, 0);
    assert_eq!(iop.load(base + 14, 1), 0x30);
    iop.store(base, 4, 0xffff0001);
    assert_eq!(iop.load(base, 4), 0x00010001);
    iop.reset();
    assert_eq!(iop.load(base + 12, 2), 0);
    assert_eq!(iop.load(base + 2, 2), 1);
}

#[test]
fn expansion_ilink_phy_status_mask_and_rearm() {
    let mut iop = Iop::new(0).unwrap();
    let base = 0x1f808400;
    let flags = base + 0x20;
    let irq = 1 << 24;
    iop.store(base + 0x10, 1, 2);
    assert_eq!(iop.load(base + 0x10, 4) & 10, 10);
    iop.store(base + 0x14, 4, 0x410a0000);
    iop.store(base + 0x14, 4, 0x81000000);
    assert_eq!(iop.load(base + 0x14, 4) & 0xc00000ff, 10);
    assert_eq!(iop.load(flags, 4), 1 << 30);
    assert_eq!(iop.interrupts.status() & irq, 0);
    iop.store(flags + 7, 1, 0x40);
    assert_eq!(iop.interrupts.status() & irq, irq);
    iop.store(0x1f801070, 4, !irq);
    iop.store(flags, 1, 0xff);
    assert_eq!(iop.load(flags, 4), 1 << 30);
    assert_eq!(iop.interrupts.status() & irq, 0);
    iop.store(flags + 3, 1, 0x40);
    assert_eq!(iop.load(flags, 4), 0);
    iop.store(base + 0x14, 4, 0x81000000);
    assert_eq!(iop.interrupts.status() & irq, irq);
    iop.store(base + 0x7c, 4, 0x40);
    assert_eq!(iop.load(flags, 4), 0);
    assert_eq!(iop.load(base + 0x10, 4), 0);
    assert_eq!(iop.load(base + 0x7c, 1), 0x40);
    iop.store(base + 0x7c, 4, 0);
    assert_eq!(iop.load(base + 0x7c, 1), 0);
}

#[test]
fn ssbus_configuration_keeps_independent_words_and_byte_enables() {
    let mut b = Iop::new(0).unwrap();
    // The BIOS base and delay tables occupy two separate banks.
    for bank in [0x1f801000, 0x1f801400] {
        for offset in (0..=32).step_by(4) {
            let addr = bank + offset;
            assert_eq!(b.load(addr, 4), 0);
            b.store(addr, 4, addr);
        }
    }
    for bank in [0x1f801000, 0x1f801400] {
        for offset in (0..=32).step_by(4) {
            let addr = bank + offset;
            assert_eq!(b.load(addr, 4), addr);
        }
    }
    b.store(0x1f801020, 4, 0x12345678);
    b.store(0x1f801021, 1, 0xab);
    b.store(0x1f801022, 2, 0xcdef);
    assert_eq!(b.load(0x1f801020, 4), 0xcdefab78);
    assert_eq!(b.load(0x1f801021, 1), 0xab);
    assert_eq!(b.load(0x1f801022, 2), 0xcdef);
    b.access(0x1f801414, Some((0x0a0b0c0d, 0xff00ff00)));
    assert_eq!(b.load(0x1f801414, 4), 0x0a800c14);
    assert_eq!(b.load(0x1f801014, 4), 0x1f801014);
    b.reset();
    assert_eq!(b.load(0x1f801414, 4), 0);
    assert_eq!(b.load(0x1f801020, 4), 0);
}

#[test]
fn ssbus_snapshot_restores_both_banks_and_resets_when_absent() {
    use super::{Machine, scheduler::snapshot};
    use emu_common::state::{State, Stream};
    let mut m = Machine::new(None, 0).unwrap();
    let old = snapshot(&mut m);
    m.board.iop.store(0x1f801010, 4, 0x1234);
    m.board.iop.store(0x1f801410, 4, 0x5678);
    let new = snapshot(&mut m);
    assert!(new.len() > old.len());
    m.reset();
    m.state(&mut Stream::Read(&new)).unwrap();
    assert_eq!(m.board.iop.load(0x1f801010, 4), 0x1234);
    assert_eq!(m.board.iop.load(0x1f801410, 4), 0x5678);
    m.state(&mut Stream::Read(&old)).unwrap();
    assert_eq!(m.board.iop.load(0x1f801010, 4), 0);
    assert_eq!(m.board.iop.load(0x1f801410, 4), 0);
    assert!(m.state(&mut Stream::Read(&new[..new.len() - 1])).is_err());
}

#[test]
fn sio2_discards_a_cancelled_card_write_before_start() {
    let mut iop = Iop::new(0).unwrap();
    let original = iop.sio.card.as_slice()[0];
    let value = !original;
    for start in [false, true] {
        iop.store(0x1f808268, 4, 0x3bc);
        iop.store(0x1f808200, 4, 0x1c0542);
        for b in [0x81, 0x42, 1, value, value] {
            iop.store(0x1f808260, 1, b.into());
        }
        assert_eq!(iop.sio.card.as_slice()[0], original);
        assert_eq!(iop.load(0x1f808274, 4), 5);
        assert_eq!(iop.sio.dma_out(0, 0), None);
        if !start {
            iop.store(0x1f808268, 4, 0x3bc);
            assert_eq!(iop.load(0x1f808274, 4), 0);
            continue;
        }
        iop.store(0x1f808268, 4, 0x3bd);
        assert_eq!(iop.sio.card.as_slice()[0], value);
        assert_eq!(iop.load(0x1f808276, 2), 7);
        assert_eq!(iop.sio.dma_out(0, 0), Some([255, 255, 255, 0x2b]));
        assert_eq!(iop.load(0x1f808274, 4), 3 << 16);
        assert_eq!(iop.sio.dma_out(0, 4), Some([255, value, 0x55, 0]));
        assert_eq!(iop.load(0x1f808274, 4), 0);
    }
}

#[test]
fn sio2_sixteen_slots_finish_once_before_or_after_dma() {
    for prefix in [0, 1, 7, 15, 16] {
        let mut iop = Iop::new(0).unwrap();
        iop.sio
            .input(0, Some(crate::ps1::Controller::Digital), 8, [128; 4]);
        iop.store(0x1f808268, 4, 0x3bc);
        for i in 0..16 {
            iop.store(0x1f808200 + i * 4, 4, 0x140570 | (i & 1));
        }
        let mut irqs = 0;
        for slot in 0..=16 {
            if slot == prefix {
                assert_eq!(iop.load(0x1f808280, 4), 0);
                irqs += usize::from(iop.sio.write(0x68, 0x3bd));
            }
            if slot == 16 {
                break;
            }
            for (offset, word) in [(0, [1, 0x42, 0, 0]), (4, [0, 0xff, 0xff, 0xff])] {
                irqs += usize::from(iop.sio.dma_in(word, slot, offset).unwrap());
            }
            if slot < 15 {
                assert_eq!(irqs, 0);
            }
        }
        assert_eq!(irqs, 1, "prefix {prefix}");
        assert_eq!(iop.load(0x1f808268, 4) & 1, 0);
        assert_eq!(iop.load(0x1f80826c, 4) >> 16, 0xaaaa);
        assert_eq!(iop.load(0x1f808280, 4), 1);
        assert_eq!(iop.load(0x1f808274, 4), 80 << 16);
        for slot in 0..16 {
            assert_eq!(
                iop.sio.dma_out(slot, 0),
                Some(if slot & 1 == 0 {
                    [255, 0x41, 0x5a, 0xf7]
                } else {
                    [255; 4]
                })
            );
            assert_eq!(iop.sio.dma_out(slot, 4), Some([255, 0, 0, 0]));
        }
    }
}

#[test]
fn sio2_irq_enables_acknowledgement_and_byte_lanes_are_independent() {
    for (control, pending, irq) in [
        (0x21, 1, false),
        (0x221, 1, true),
        (0x101, 3, true),
        (0x121, 1, false),
    ] {
        let mut b = Iop::new(0).unwrap();
        b.store(0x1f808268, 4, 0x3bc);
        b.store(0x1f808200, 4, 0x140541);
        b.store(0x1f808268, 4, control);
        for byte in [1, 0x42, 0, 0] {
            b.store(0x1f808260, 1, byte);
        }
        assert_eq!(b.load(0x1f808280, 4), 0);
        assert_eq!(b.load(0x1f80826c, 4) & 0x1000, 0);
        b.store(0x1f808260, 1, 0);
        assert_eq!(b.interrupts.status() & (1 << 17) != 0, irq);
        assert_eq!(b.load(0x1f808280, 4), pending);
        b.store(0x1f808281, 1, 0xff);
        b.store(0x1f808280, 4, 0);
        assert_eq!(b.load(0x1f808280, 1), pending);
        b.store(0x1f808280, 1, 1);
        assert_eq!(b.load(0x1f808280, 4), pending & 2);
        b.store(0x1f808280, 4, 2);
        assert_eq!(b.load(0x1f808280, 4), 0);
    }
}

#[test]
fn sio2_snapshot_preserves_unsent_bytes_port_timing_and_interrupts() {
    use super::{Machine, scheduler::snapshot};
    use emu_common::state::{State, Stream};
    let mut m = Machine::new(None, 0).unwrap();
    let old = snapshot(&mut m);
    let b = &mut m.board.iop;
    b.store(0x1f808268, 4, 0x3bc);
    b.store(0x1f808200, 4, 0x140541);
    b.store(0x1f808201, 1, 4);
    assert_eq!(b.load(0x1f808200, 4), 0x140441);
    for i in 0..8 {
        b.store(0x1f808240 + 4 * i, 4, 0x12340000 + i);
        b.store(0x1f808241 + 4 * i, 1, 0xab);
    }
    for byte in [1, 0x42, 0, 0] {
        b.store(0x1f808260, 1, byte);
    }
    let queued = snapshot(&mut m);
    m.reset();
    m.state(&mut Stream::Read(&queued)).unwrap();
    let b = &mut m.board.iop;
    assert_eq!(b.load(0x1f808274, 4), 4);
    for i in 0..8 {
        assert_eq!(b.load(0x1f808240 + 4 * i, 4), 0x1234ab00 + i);
    }
    b.store(0x1f808268, 4, 0x3bd);
    let done = snapshot(&mut m);
    m.reset();
    m.state(&mut Stream::Read(&done)).unwrap();
    assert_eq!(m.board.iop.load(0x1f808280, 4), 1);
    assert_eq!(m.board.iop.load(0x1f808274, 4), 5 << 16);
    m.state(&mut Stream::Read(&old)).unwrap();
    assert_eq!(m.board.iop.load(0x1f808280, 4), 0);
    assert_eq!(m.board.iop.load(0x1f808240, 4), 0);
    assert!(m.state(&mut Stream::Read(&done[..done.len() - 1])).is_err());
}

#[test]
fn sio2_dma_backpressure_stops_whole_words_and_wakes_both_channels() {
    let mut b = Iop::new(0).unwrap();
    // Four 134-byte replies in four 144-byte DMA blocks. Padding
    // cannot become part of the following card transaction.
    b.store(0x1f808268, 4, 0x3bc);
    for i in 0..4 {
        b.store(0x1f808200 + i * 4, 4, 0x2188672);
        let at = i as usize * 144;
        let block = &mut b.ram.as_mut_slice()[at..at + 144];
        block[..3].copy_from_slice(&[0x81, 0x43, 128]);
        block[134..].fill(0xee);
    }
    b.store(0x1f801544, 4, 0x40024);
    b.store(0x1f801548, 4, 0x01000201);
    b.advance(200, false);
    assert_eq!(b.load(0x1f801540, 4), 144 + 120);
    assert_eq!(b.load(0x1f808274, 4), 254);
    assert_ne!(b.load(0x1f801548, 4) & (1 << 24), 0);
    b.store(0x1f808268, 4, 0x3bd);
    b.advance(200, false);
    assert_eq!(b.load(0x1f808274, 4) >> 16, 134);
    assert_eq!(b.load(0x1f808280, 4), 0);
    assert_eq!(b.load(0x1f808268, 4) & 1, 1);
    b.store(0x1f801550, 4, 0x800);
    b.store(0x1f801554, 4, 0x40024);
    b.store(0x1f801558, 4, 0x41000200);
    for _ in 0..300 {
        b.advance(1, false);
    }
    for ch in [0x1f801548, 0x1f801558] {
        assert_eq!(b.load(ch, 4) & (1 << 24), 0);
    }
    assert_eq!(b.load(0x1f808274, 4), 0);
    assert_eq!(b.load(0x1f808280, 4), 1);
    assert_ne!(b.interrupts.status() & (1 << 17), 0);
    for i in 0..4 {
        let at = 0x800 + 144 * i;
        let block = &b.ram.as_slice()[at..at + 144];
        assert_eq!(&block[..4], &[255, 255, 255, 0x2b]);
        assert_eq!(
            &block[4..132],
            &b.sio.card.as_slice()[128 * i..128 * (i + 1)]
        );
        assert_eq!(block[132], block[4..132].iter().fold(0, |a, x| a ^ x));
        assert_eq!(block[133], 0x55);
        assert_eq!(&block[134..], &[0; 10]);
    }
}

#[test]
fn sio2_pio_reports_fifo_errors_and_restarts_when_a_reply_fits() {
    let mut b = Iop::new(0).unwrap();
    b.store(0x1f808268, 4, 0x3bc);
    assert_eq!(b.load(0x1f808264, 1), 0);
    for _ in 0..257 {
        b.store(0x1f808260, 1, 0xff);
    }
    assert_eq!(b.load(0x1f808274, 4), 1 << 27 | 1 << 10 | 256);
    b.store(0x1f808268, 4, 0xbc);
    assert_eq!(b.load(0x1f808274, 4), 0);
    // Two short card queries, the first taking the whole receive FIFO.
    b.store(0x1f808200, 4, (256 << 18) | 0x242);
    b.store(0x1f808204, 4, (5 << 18) | 0x242);
    for byte in [0x81, 0x28, 0x81, 0x28] {
        b.store(0x1f808260, 1, byte);
    }
    // Enable completion without reapplying the RESET command.
    b.store(0x1f808269, 1, 2);
    assert_eq!(b.load(0x1f808274, 4), 4);
    b.store(0x1f808268, 1, 0xbd);
    assert_eq!(b.load(0x1f808274, 4), 256 << 16 | 2);
    assert_eq!(b.load(0x1f80826c, 4) & 0x1f00, 0x100);
    for byte in [255, 255, 0x2b, 0x55, 0x55] {
        assert_eq!(b.load(0x1f808280, 4), 0);
        assert_eq!(b.load(0x1f808264, 1), byte);
    }
    assert_eq!(b.load(0x1f808274, 4), 256 << 16);
    assert_eq!(b.load(0x1f80826c, 4) & 0x1f00, 0x1200);
    assert_eq!(b.load(0x1f808280, 4), 1);
    assert_ne!(b.interrupts.status() & (1 << 17), 0);
}

#[test]
fn sio2_mixed_descriptor_lengths_preserve_each_dma_reply() {
    let mut sio = Sio2::new().unwrap();
    sio.input(0, Some(crate::ps1::Controller::Digital), 0x4008, [128; 4]);
    let mut seed = 17u32;
    let mut length = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        5 + ((seed >> 8) % 252) as usize
    };
    for count in (1..=16).cycle().take(96) {
        sio.write(0x68, 0x3bc);
        sio.write(0x80, 3);
        let mut sizes = [(0, 0); 16];
        for (slot, (n, m)) in sizes.iter_mut().enumerate() {
            if slot < count {
                *n = length();
                *m = length();
            }
            sio.write(
                4 * slot,
                (*n as u32) << 8 | (*m as u32) << 18 | 0x70 | (slot as u32 & 1),
            );
        }
        let start = length();
        let mut tx = 0;
        let mut rx = 0;
        let mut irqs = 0;
        // Each block contains up to 256 payload bytes. Transmit and
        // receive are independent and may be stalled on different slots.
        for tick in 0..4096 {
            if tick == start {
                irqs += usize::from(sio.write(0x68, 0x3bd));
            }
            if tx < 64 * count {
                let pos = tx % 64 * 4;
                let bytes = if pos == 0 { [1, 0x42, 0, 0] } else { [0; 4] };
                if let Some(irq) = sio.dma_in(bytes, tx / 64, pos) {
                    tx += 1;
                    irqs += usize::from(irq);
                }
            }
            if rx < 64 * count && tick % 3 != 0 {
                let slot = rx / 64;
                let pos = rx % 64 * 4;
                if let Some(word) = sio.dma_out(slot, pos) {
                    for (i, b) in word.into_iter().enumerate() {
                        let offset = pos + i;
                        let expected = if offset >= sizes[slot].1 {
                            0
                        } else if slot % 2 == 1 || offset >= 5 {
                            255
                        } else {
                            [255, 0x41, 0x5a, 0xf7, 0xbf][offset]
                        };
                        assert_eq!(b, expected, "slot {slot} byte {offset}");
                    }
                    rx += 1;
                    irqs += usize::from(sio.resume());
                }
            }
            if rx == 64 * count && tx == 64 * count {
                break;
            }
        }
        assert_eq!((tx, rx, irqs), (64 * count, 64 * count, 1));
        assert_eq!(sio.read(0x74), 0);
        assert_eq!(sio.read(0x6c) >> 16, 0xaaaa & ((1 << count) - 1));
    }
}

#[test]
fn iop_cache_control_is_separate_from_boot_rom() {
    let rom = Rom::new().unwrap();
    let mut iop = Iop::new(0).unwrap();
    let mut bus = IopBus::<false>(&mut iop, &rom);
    let ctrl = 0xfffe_0130;
    // Save, change and restore the word as the IOP cache flush code does.
    let saved = bus.read(ctrl, Width::Word).unwrap();
    assert_eq!(saved, 0);
    bus.write(ctrl, Width::Word, 0x1e988).unwrap();
    assert_eq!(bus.read(ctrl, Width::Word), Ok(0x1e988));
    assert_eq!(bus.read(0xbffe_0130, Width::Word), Ok(0));
    assert_eq!(bus.read(0x1ffe_0130, Width::Word), Ok(0));
    assert_eq!(bus.instruction(0x9ffe_0130), Some(0));
    assert_eq!(bus.instruction(ctrl), None);
    assert!(!bus.is_ram(ctrl));
    bus.write(ctrl, Width::Word, saved).unwrap();
    assert_eq!(bus.read(ctrl, Width::Word), Ok(saved));
    bus.write(ctrl, Width::Half, 0xffff).unwrap();
    bus.write_masked32(ctrl, 0x1234_5678, 0b1010).unwrap();
    assert_eq!(bus.read(ctrl, Width::Word), Ok(0x1200_52bf));
    assert_eq!(bus.read(ctrl + 1, Width::Byte), Ok(0x52));
    bus.0.reset();
    assert_eq!(bus.read(ctrl, Width::Word), Ok(0));
}

#[test]
fn iop_cache_control_round_trips_after_the_serial_extension() {
    use super::{Machine, scheduler::snapshot};
    use emu_common::state::{State, Stream};
    let mut m = Machine::new(None, 0).unwrap();
    let rom = Rom::new().unwrap();
    let ctrl = 0xfffe_0130;
    m.board.iop.store(0x1f808240, 4, 0x1234);
    let old = snapshot(&mut m);
    IopBus::<false>(&mut m.board.iop, &rom)
        .write(ctrl, Width::Word, 0x1e988)
        .unwrap();
    let mut new = snapshot(&mut m);
    assert_eq!(new.len(), old.len() + 4);
    m.reset();
    m.state(&mut Stream::Read(&new)).unwrap();
    assert_eq!(
        IopBus::<false>(&mut m.board.iop, &rom).read(ctrl, Width::Word),
        Ok(0x1e988)
    );
    assert_eq!(m.board.iop.load(0x1f808240, 4), 0x1234);
    m.state(&mut Stream::Read(&old)).unwrap();
    assert_eq!(
        IopBus::<false>(&mut m.board.iop, &rom).read(ctrl, Width::Word),
        Ok(0)
    );
    assert!(m.state(&mut Stream::Read(&new[..new.len() - 1])).is_err());
    new[old.len()] |= 1 << 6;
    assert!(m.state(&mut Stream::Read(&new)).is_err());
}
