//! EE DMA. Each service grant consumes at most one quadword or tag.
//! An empty destination FIFO leaves the transfer live for the next turn.
use super::{Board, scheduler::IRQ_LATENCY, vif::Scan};
use emu_common::{
    state::{self, State, Stream},
    state_fields,
};
#[derive(Default, Clone, Copy)]
struct Channel {
    regs: [u32; 9],
    end: bool,
    // Interleave burst count, or the deferred second VIF word of a
    // source-chain tag. These two DMA modes are mutually exclusive.
    burst: u32,
    lane: u8,
}
const TAG_WORD: u8 = 4;
const PCE: u32 = 1 << 31;

/// EE User's Manual §5.3.3. Bits 27:26 of either tag format
/// leave priority alone (00), disable it (10) or enable it (11).
fn tag_priority(tag: u128) -> Option<u32> {
    (tag & (1 << 27) != 0).then_some((tag as u32 & (1 << 26)) << 5)
}
/// What a channel does over the next bus grants.
pub(super) struct Reach {
    /// Those that stay inside the guarded memory.
    pub grants: u32,
    /// The last of them ends the transfer, or suspends it for good.
    pub end: bool,
    /// Those before one with a command that interrupts, if any does.
    pub quiet: u32,
}
state_fields!(Channel, regs, end, burst, lane; |c| c.lane <= TAG_WORD);
pub(super) struct Dmac {
    ch: [Channel; 10],
    global: [u32; 7],
    enable: u32,
    // Derived from CHCR.STR. Usually only a VIF and/or SIF channel
    // is armed during millions of half-rate bus grants per field.
    armed: u16,
    // Derived from D_CTRL, D_ENABLE and D_PCR. Keep the eligibility
    // of idle channels too. Starting one only needs to set STR.
    eligible: u16,
}
impl Default for Dmac {
    fn default() -> Self {
        Self {
            ch: Default::default(),
            global: [0; 7],
            enable: 0x1201,
            armed: 0,
            eligible: 0,
        }
    }
}
impl State for Dmac {
    fn state(&mut self, s: &mut Stream<'_>) -> state::Result {
        self.ch.state(s)?;
        self.global.state(s)?;
        self.enable.state(s)?;
        if s.reading() {
            self.refresh_eligibility();
            self.armed = 0;
            for (n, c) in self.ch.iter().enumerate() {
                self.armed |= ((c.regs[0] >> 8 & 1) as u16) << n;
            }
        }
        Ok(())
    }
}

/// Looks for the first grant that lets a VIF interrupt.
struct Watch {
    scan: Option<Scan>,
    /// The grants before that one.
    quiet: u32,
}
impl Watch {
    /// The grants from `at` on deliver this data, some words of which the
    /// VIF has already seen.
    fn see(&mut self, at: u32, data: &[u8], seen: usize) {
        let scan = self.scan.as_mut();
        if let Some(word) = scan.and_then(|s| s.find(&data[4 * seen..])) {
            self.stop(at + (seen + word) as u32 / 4);
        }
    }
    fn stop(&mut self, at: u32) {
        if self.scan.take().is_some() {
            self.quiet = at;
        }
    }
}

/// Up to `count` quadwords from `addr` on, short of where the memory wraps.
#[inline]
fn dma_span<'a>(ram: &'a [u8], scratch: &'a [u8], addr: u32, count: u32) -> &'a [u8] {
    let data = if addr >> 31 != 0 {
        &scratch[addr as usize & 0x3ff0..]
    } else {
        &ram[addr as usize & 0x1fffff0..]
    };
    &data[..data.len().min(16 * count as usize)]
}

/// Where a DMA address is on the EE bus.
fn physical(addr: u32) -> u32 {
    if addr >> 31 != 0 {
        0x70000000 | addr & 0x3ff0
    } else {
        addr & 0x1fffff0
    }
}

// Preserve channel priority, even when several transfers finish together.
fn channels(mut bits: u16) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let n = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        Some(n)
    })
}
const BASES: [u32; 10] = [
    0x8000, 0x9000, 0xa000, 0xb000, 0xb400, 0xc000, 0xc400, 0xc800, 0xd000, 0xd400,
];
impl Dmac {
    #[cfg(feature = "ps2-debug")]
    pub fn armed_mask(&self) -> u16 {
        self.armed
    }

    // The two SPR channels use burst mode. Without cycle stealing
    // the DMA master holds the bus until the transfer finishes.
    pub fn spr_burst(&self) -> bool {
        self.global[0] & 2 == 0 && self.served() & 0x300 != 0
    }
    pub fn poll(&self, at: u32) -> Option<u32> {
        match at {
            0xe000 => Some(self.global[0]),
            0xe010 => Some(self.global[1]),
            _ if at & 15 == 0 => BASES
                .iter()
                .position(|&base| at.wrapping_sub(base) < 0x40)
                .map(|n| self.channel_read(n, (at - BASES[n]) as usize / 16)),
            _ => None,
        }
    }
    /// A register the devices cannot change before the EE is synchronized.
    pub fn settled(&self, at: u32) -> bool {
        at != 0xe010
            && BASES
                .iter()
                .position(|&base| at.wrapping_sub(base) < 0x90)
                .is_none_or(|n| !self.armed(n))
    }
    /// Setup words on an idle channel cannot affect a grant until STR
    /// is written. SPR_FROM.MADR is also the MFIFO producer pointer, so
    /// even an idle producer can change a live drain's next grant.
    pub(super) fn setup_word(&mut self, at: u32, value: u32) -> bool {
        if at & 15 != 0 || at == 0xd010 && self.ring(8) {
            return false;
        }
        let Some(n) = BASES.iter().position(|&base| match at.wrapping_sub(base) {
            // Do not let STR change, even for a currently idle channel.
            0 => value & 0x100 == 0,
            0x10 | 0x20 | 0x30 => true,
            // Only the scratchpad channels implement SADR.
            0x80 => base == BASES[8] || base == BASES[9],
            _ => false,
        }) else {
            return false;
        };
        if self.armed(n) {
            return false;
        }
        self.reg(at, Some(value));
        true
    }

    /// D_STAT acknowledges a completion with a one. Only STR can
    /// arm an idle channel, and writing STR still ends the EE burst.
    /// Only a pending, enabled completion could change the interrupt
    /// line. Clearing an already clear bit on an idle channel is a no-op
    /// even if enabled. BC0 sees the new latch on the next instruction.
    pub(super) fn acknowledge_idle(&mut self, bits: u32) -> bool {
        let pending = self.global[1] & (self.global[1] >> 16);
        let forbidden = !0x3ff | u32::from(self.armed) | pending;
        if bits & forbidden != 0 {
            return false;
        }
        self.global[1] &= !bits;
        true
    }

    pub fn armed(&self, n: usize) -> bool {
        self.armed & 1 << n != 0
    }
    /// CPC affects the EE's next BC0. Changing priority can suspend
    /// or revive a DMA channel, so defer those writes to the scheduler.
    pub(super) fn select_completions(&mut self, value: u32) -> bool {
        if (self.global[2] | value) & PCE != 0 {
            return false;
        }
        self.global[2] = value;
        true
    }

    pub(super) fn enable(&mut self, value: Option<u32>) -> u32 {
        if let Some(v) = value {
            self.enable = v;
            self.refresh_eligibility();
        }
        self.enable
    }

    // A CPC-only burst store cannot change this mask. D_CTRL, D_ENABLE,
    // D_PCR and chain tags are written much less often than grants occur.
    fn refresh_eligibility(&mut self) {
        self.eligible = if self.global[0] & 1 == 0 || self.enable & 65536 != 0 {
            0
        } else if self.global[2] & PCE != 0 {
            (self.global[2] >> 16) as u16 & 0x3ff
        } else {
            0x3ff
        };
    }

    /// DMAE, PCE, CDE and STR in the D_PCR grant condition. A
    /// suspended channel keeps STR and all its transfer state.
    pub fn served(&self) -> u16 {
        self.armed & self.eligible
    }
    /// As served, in priority order.
    pub fn channels(&self) -> impl Iterator<Item = usize> + use<> {
        channels(self.served())
    }
    pub fn active(&self, sif: &super::sif::Sif, ipu: &super::ipu::Ipu) -> bool {
        self.channels().any(|n| self.can_use_bus(n, sif, ipu))
    }
    /// Blocked payloads sleep until the EE, the IOP or another channel
    /// intervenes. A tag fetch or completion still takes a bus grant.
    pub fn can_use_bus(&self, n: usize, sif: &super::sif::Sif, ipu: &super::ipu::Ipu) -> bool {
        let c = &self.ch[n];
        let payload = c.regs[2] != 0;
        match n {
            // Once the empty event has latched, a stalled MFIFO drain
            // cannot advance until SPR_FROM moves MADR or the EE changes a
            // register. An active producer still requests its own grant.
            1 | 2
                if self.global[1] & (1 << 14) != 0
                    && self.global[0] >> 2 & 3 == n as u32 + 1
                    && c.regs[0] & 12 == 4
                    && c.lane != TAG_WORD =>
            {
                let producer = self.ch[8].regs[1];
                if payload {
                    c.reference_tag() || c.regs[1] != producer
                } else {
                    c.end || c.regs[3] != producer
                }
            }
            3 if payload => !ipu.output_empty(),
            4 if payload => !ipu.input_full(),
            5 => !c.sif_wait(sif),
            _ => true,
        }
    }
    /// Snapshot a bounded prefix without advancing the actual channel.
    /// A transfer may change at any time after this copy. Only the live
    /// VU inputs, never the predicted DMA path, authorize a result.
    pub(super) fn preview_vif1(&self, ram: &[u8], scratch: &[u8], bytes: &mut Vec<u8>) {
        bytes.clear();
        let mut ch = self.ch[1];
        let drain = self.drains(1);
        if !self.armed(1) || ch.regs[0] & 9 != 1 || ch.lane != 0 {
            return;
        }
        // Zero-length tags can form cycles without filling the buffer.
        let mut tags = 256;
        while bytes.len() < bytes.capacity() {
            let room = bytes.capacity() - bytes.len();
            if ch.regs[2] != 0 {
                let inline = drain && !ch.reference_tag();
                let mut words = ch.regs[2].min(65535);
                if inline {
                    words = words.min(self.ring_words(ch.regs[1]));
                }
                if words == 0 {
                    break;
                }
                let data = dma_span(ram, scratch, ch.regs[1], words);
                if data.len() >= room {
                    bytes.extend_from_slice(&data[..room]);
                    break;
                }
                bytes.extend_from_slice(data);
                ch.regs[2] -= (data.len() / 16) as u32;
                ch.regs[1] = ch.regs[1].wrapping_add(data.len() as u32);
                if inline {
                    ch.regs[1] = self.wrap(ch.regs[1]);
                }
            } else if ch.regs[0] & 4 != 0 && !ch.end && tags > 0 {
                if drain && ch.regs[3] == self.ch[8].regs[1] {
                    break;
                }
                tags -= 1;
                let data = dma_span(ram, scratch, ch.regs[3], 1);
                ch.tag(u128::from_le_bytes(data.try_into().unwrap()), false);
                if drain {
                    ch.regs[3] = self.wrap(ch.regs[3]);
                    if ch.regs[2] != 0 && !ch.reference_tag() {
                        ch.regs[1] = self.wrap(ch.regs[1]);
                    }
                }
                if ch.regs[0] & 64 != 0 {
                    bytes.extend_from_slice(&data[8..8 + room.min(8)]);
                }
            } else {
                break;
            }
        }
    }

    /// Interior payload grants for VIF0, VIF1 or PATH3. The last
    /// quadword, a tag, an empty event and any partial VIF grant still
    /// need ordinary bus arbitration.
    pub fn stream_words(&self, n: usize) -> u32 {
        let c = &self.ch[n];
        if self.served() & (1 << n) == 0
            || c.regs[0] & 8 != 0
            || n != 2 && (c.regs[0] & 1 == 0 || c.lane != 0)
        {
            return 0;
        }
        let words = c.regs[2].saturating_sub(1);
        if !self.drains(n) {
            words
        } else if !c.reference_tag() {
            words.min(self.ring_words(c.regs[1]))
        } else if c.regs[3] == self.ch[8].regs[1] && self.global[1] & 1 << 14 == 0 {
            0 // This payload still has to report the empty ring.
        } else {
            words
        }
    }

    fn finish_stream(&mut self, n: usize, grants: u32) {
        let mut next = self.ch[n].regs[1].wrapping_add(16 * grants);
        if self.drains(n) && !self.ch[n].reference_tag() {
            next = self.wrap(next);
        }
        self.ch[n].regs[1] = next;
        self.ch[n].regs[2] -= grants;
    }
    /// The IOP observes these transfers on its next tick.
    pub fn reaches_iop(&self, sif: &super::sif::Sif) -> bool {
        self.armed & 0xc0 != 0 || self.armed & 32 != 0 && !self.ch[5].sif_wait(sif)
    }
    /// The end of this transfer, or an empty MFIFO, interrupts the EE.
    pub fn signals(&self, n: usize) -> bool {
        let empty = if self.ring(n) { 1 << 14 } else { 0 };
        self.global[1] >> 16 & (1 << n | empty) != 0
    }
    // SPR_FROM feeds VIF1 or GIF through a ring buffer in RAM.
    fn ring(&self, n: usize) -> bool {
        match self.global[0] >> 2 & 3 {
            2 => n == 1 || n == 8,
            3 => n == 2 || n == 8,
            _ => false,
        }
    }
    // A source chain that takes its tags and inline payloads from the ring.
    pub fn drains(&self, n: usize) -> bool {
        n != 8 && self.ring(n) && self.ch[n].regs[0] & 12 == 4
    }
    // Only the low consecutive bits that wrapping preserves can advance
    // linearly. A hole in RBSR or a bit forced high by RBOR can redirect
    // the very next grant, even when the current address is in the ring.
    fn linear_words(&self, addr: u32) -> u32 {
        if self.wrap(addr) != addr {
            return 1;
        }
        let variable = (self.global[4] & !self.global[5] & 0x7fff_fff0) >> 4;
        let span = 1 << variable.trailing_ones();
        span - ((addr >> 4) & (span - 1))
    }
    // A drain must also stop before the first unwritten quadword.
    fn ring_words(&self, addr: u32) -> u32 {
        let producer = self.ch[8].regs[1];
        let words = self.linear_words(addr);
        if producer >= addr {
            words.min((producer - addr).div_ceil(16))
        } else {
            words
        }
    }
    fn wrap(&self, addr: u32) -> u32 {
        self.global[5] & 0x7fff_fff0 | addr & self.global[4] & 0x7fff_fff0
    }
    pub fn irq(&self) -> bool {
        let status = self.global[1];
        status & (status >> 16) & 0x7fff != 0 || status & 0x8000 != 0
    }
    pub fn condition(&self) -> bool {
        self.global[1] & self.global[2] & 1023 == self.global[2] & 1023
    }
    pub fn reg(&mut self, at: u32, value: Option<u32>) -> u32 {
        if (0xe000..0xe070).contains(&at) {
            let i = (at - 0xe000) as usize / 16;
            if let Some(v) = value {
                let old = self.global[i];
                self.global[i] = if i == 1 {
                    (old & !(v & 65535)) ^ (v & 0xffff0000)
                } else {
                    v
                };
                if matches!(i, 0 | 2) {
                    self.refresh_eligibility();
                }
            }
            return self.global[i];
        }
        let Some(n) = BASES.iter().position(|&base| at.wrapping_sub(base) < 0x90) else {
            emu_common::probe::register(0x10000000 | at, value.is_some());
            return 0;
        };
        let ch = &mut self.ch[n];
        let i = (at - BASES[n]) as usize / 16;
        if let Some(v) = value {
            if i == 0 {
                if v & 0x10c == 0x10c {
                    emu_common::probe::gap("DMAC-reserved-mode", n as u32);
                }
                self.armed = (self.armed & !(1 << n)) | (((v >> 8 & 1) as u16) << n);
            }
            // Stopping a running chain clears STR but keeps the tag latched
            // in CHCR. The IPU driver saves that tag after stopping DMA.
            if i == 0 && ch.regs[0] & 256 != 0 && v & 256 == 0 {
                ch.regs[0] &= !256;
                return ch.regs[0];
            }
            ch.regs[i] = match i {
                // The scratchpad channels have a separate local address.
                // MADR always addresses the main bus on these ports.
                1 if n >= 8 => v & 0x7fff_fff0,
                2 => v & 65535,
                8 if n >= 8 => v & 0x3ff0,
                _ => v,
            };
            if i == 0 {
                // A nonzero QWC resumes the current payload. Its tag can
                // terminate the chain before the next TADR fetch.
                ch.end = v & 12 == 4 && ch.regs[2] != 0 && ch.last_tag(matches!(n, 3 | 5 | 8));
                ch.lane = 0;
                ch.burst = 0
            }
            return ch.regs[i];
        }
        self.channel_read(n, i)
    }

    pub fn tracks_payload(&self, n: usize) -> bool {
        let ch = &self.ch[n];
        matches!(n, 1 | 2)
            && self.global[0] >> 2 & 3 == n as u32 + 1
            && ch.regs[0] & 0x10c == 0x104
            && ch.regs[2] != 0
            && matches!(ch.regs[0] >> 28 & 7, 1 | 7)
    }

    fn channel_read(&self, n: usize, i: usize) -> u32 {
        let ch = &self.ch[n];
        if i == 3 && self.tracks_payload(n) {
            // The producer polls the drain's TADR for free ring space.
            // During CNT/END it tracks the next unconsumed inline word.
            // Keep the eventual tag address latched for the next fetch.
            return ch.regs[1];
        }
        ch.regs[i]
    }
}
impl Channel {
    fn sif_wait(&self, sif: &super::sif::Sif) -> bool {
        (self.regs[2] != 0 || self.regs[0] & 12 == 4 && !self.end) && sif.to_ee.empty()
    }

    fn last_tag(&self, dest: bool) -> bool {
        let ctrl = self.regs[0];
        let id = ctrl >> 28 & 7;
        (!dest && id == 0) || id == 7 || ctrl & 128 != 0 && ctrl >> 31 != 0
    }

    fn reference_tag(&self) -> bool {
        matches!(self.regs[0] >> 28 & 7, 0 | 3 | 4)
    }

    fn tag(&mut self, v: u128, dest: bool) {
        let [ctrl, _, _, tag, ..] = self.regs;
        let size = v as u32 & 65535;
        let id = v >> 28 & 7;
        let addr = (v >> 32) as u32 & !15;
        let next = tag.wrapping_add(16);
        let after = next.wrapping_add(size * 16);
        let stack = (ctrl >> 4 & 3) as usize;
        self.regs[0] = ctrl & 65535 | v as u32 & 0xffff0000;
        self.regs[1] = if dest || matches!(id, 0 | 3 | 4) {
            addr
        } else {
            next
        };
        self.regs[2] = size;
        self.end = self.last_tag(dest);
        self.regs[3] = match id {
            1 => after,
            7 if !dest => tag, // END has inline data but no next source tag
            7 => after,
            2 => addr,
            5 if stack < 2 => {
                self.regs[4 + stack] = after;
                self.regs[0] += 16;
                addr
            }
            6 if (1..=2).contains(&stack) => {
                self.regs[0] -= 16;
                self.regs[3 + stack]
            }
            5 | 6 => {
                self.end = true;
                next
            }
            _ => next,
        };
    }
}
impl Board {
    pub(super) fn vif_waits_for_unit(&self, n: usize) -> bool {
        if n == 0 {
            self.vu0.blocks_vif()
        } else {
            self.vu1_running() || self.vu1.blocks_vif()
        }
    }
    pub(super) fn vif_blocked(&self, n: usize) -> bool {
        self.vif[n].waiting(self.vif_waits_for_unit(n), &self.gif)
            || self.vif[n].direct_blocked(&self.gif)
    }
    /// Only regular EE-to-VIF data can enter the queue while the
    /// decoder is stalled. Keep tags, reverse reads and MFIFO drains
    /// on the existing word-accurate path.
    pub(super) fn vif_dma_blocked(&self, n: usize) -> bool {
        let ch = &self.dmac.ch[n];
        if self.vif[n].stalled() {
            return ch.regs[0] & 0xc != 0
                || n == 1 && ch.regs[0] & 1 == 0
                || self.vif[n].space(n) < 4;
        }
        self.vif[n].pending() || self.vif_blocked(n)
    }
    /// A launch command that holds up its VIF starts the microprogram on
    /// the first bus grant that finds the unit and the GIF paths idle.
    pub(super) fn service_vif(&mut self) -> bool {
        let mut moved = false;
        for n in 0..2 {
            if self.vif[n].launching() && !self.vif_blocked(n) {
                let asserted = self.vif[n].irq;
                if n == 0 {
                    self.vif[0].launch(&mut self.vu0);
                } else {
                    self.vif[1].launch(&mut self.vu1);
                }
                self.raise_vif(n, asserted);
                moved = true;
            }
            for _ in 0..4 {
                if !self.vif[n].pending() || self.vif_blocked(n) {
                    break;
                }
                let word = self.vif[n].dequeue();
                self.vif_word(n, word);
                moved = true;
            }
        }
        moved
    }
    fn dma_read(&self, addr: u32) -> u128 {
        let data = dma_span(self.ram.as_slice(), self.scratch.as_slice(), addr, 1);
        u128::from_le_bytes(data.try_into().unwrap())
    }
    fn dma_write(&mut self, addr: u32, v: u128) {
        self.dma_writes |= cpu_r5900::WaitLoop::page_bit(physical(addr));
        let data = if addr >> 31 != 0 {
            &mut self.scratch.as_mut_slice()[addr as usize & 0x3ff0..]
        } else {
            &mut self.ram.as_mut_slice()[addr as usize & 0x1fffff0..]
        };
        data[..16].copy_from_slice(&v.to_le_bytes())
    }
    // Guard up to `count` quadwords. Return how many are now protected.
    fn guard(&mut self, addr: u32, count: u32, write: bool) -> u32 {
        let start = physical(addr);
        let end = if addr >> 31 != 0 {
            0x70004000
        } else {
            0x2000000
        };
        let count = count.min((end - start) / 16);
        if count != 0 && self.guards.add(start, count * 16, write) {
            count
        } else {
            0
        }
    }

    /// Follow a channel for up to `limit` bus grants without moving it, and
    /// guard the memory they touch. Later grants stay unknown. `scan` looks
    /// at the data, which only the channels before this one may replace.
    pub fn reach(&mut self, n: usize, limit: u32, scan: Option<Scan>) -> Reach {
        let quiet = u32::MAX;
        let mut watch = Watch { scan, quiet };
        let (grants, end) = self.walk(n, limit, &mut watch);
        let quiet = watch.quiet;
        Reach { grants, end, quiet }
    }

    fn walk(&mut self, n: usize, limit: u32, watch: &mut Watch) -> (u32, bool) {
        let mut ch = self.dmac.ch[n];
        let mode = ch.regs[0] >> 2 & 3;
        let ring = self.dmac.ring(n);
        let drain = ring && n != 8 && mode == 1;
        let producer = self.dmac.ch[8].regs[1];
        let latched = self.dmac.global[1] >> 14 & 1;
        let from = matches!(n, 3 | 5 | 8);
        let transfer = matches!(n, 9) && ch.regs[0] & 64 != 0;
        let mut grants = 0;
        if mode > 1 || n == 7 {
            return (0, false);
        }
        // SPR_FROM can refill the ring. Otherwise the drain sleeps from
        // the grant that latches the empty event.
        let refills = self.dmac.armed(8);
        let empty = |grants| (grants + if refills { 0 } else { 1 - latched }, !refills);
        // Nothing matters any more once the interrupt has reached the EE.
        while grants < limit.min(watch.quiet.saturating_add(1 + IRQ_LATENCY / 2)) {
            if n <= 1 && ch.lane == TAG_WORD {
                watch.see(grants, &ch.burst.to_le_bytes(), 0);
                ch.lane = 0;
                grants += 1;
            } else if ch.regs[2] == 0 && mode == 1 && !ch.end {
                if drain && ch.regs[3] == producer {
                    return empty(grants);
                }
                // A destination tag arrives with the data, and another
                // channel may still write a source tag.
                if from
                    || self.guards.replaces(physical(ch.regs[3]), 16)
                    || self.guard(ch.regs[3], 1, false) == 0
                    || transfer && self.guard(ch.regs[8] | 1 << 31, 1, true) == 0
                {
                    break;
                }
                let tag = self.dma_read(ch.regs[3]);
                // An unguarded channel can wake up on the next grant.
                // Even if no channel wakes, an SPR burst can release the EE.
                if tag_priority(tag).is_some_and(|p| p != self.dmac.global[2] & PCE) {
                    break;
                }
                ch.tag(tag, false);
                if watch.scan.is_some() && ch.regs[0] & 64 != 0 {
                    watch.see(grants, &tag.to_le_bytes(), 2);
                }
                if transfer {
                    ch.regs[8] = ch.regs[8].wrapping_add(16) & 16383;
                }
                if drain {
                    ch.regs[3] = self.dmac.wrap(ch.regs[3]);
                    if ch.regs[2] != 0 && !ch.reference_tag() {
                        ch.regs[1] = self.dmac.wrap(ch.regs[1]);
                    }
                }
                grants += 1;
            } else if ch.regs[2] == 0 {
                grants += 1;
            } else {
                let a = ch.regs[1];
                let mut count = ch.regs[2].min(limit - grants);
                let inline = drain && !ch.reference_tag();
                if inline && a == producer {
                    return empty(grants);
                }
                if drain && !inline && ch.regs[3] == producer && self.dmac.global[1] >> 30 & 1 != 0
                {
                    break; // Each external quadword reports the empty ring.
                }
                if inline {
                    count = count.min(self.dmac.ring_words(a));
                } else if n == 8 && ring {
                    count = count.min(self.dmac.linear_words(a));
                }
                count = self.guard(a, count, from || n == 1 && ch.regs[0] & 1 == 0);
                if n >= 8 {
                    count = self.guard(ch.regs[8] | 1 << 31, count, n == 9);
                    ch.regs[8] = ch.regs[8].wrapping_add(16 * count) & 16383;
                }
                if count == 0 {
                    break;
                }
                if watch.scan.is_some() && (n == 0 || ch.regs[0] & 1 != 0) {
                    if self.guards.replaces(physical(a), 16 * count) {
                        watch.stop(grants);
                    }
                    let data = dma_span(self.ram.as_slice(), self.scratch.as_slice(), a, count);
                    watch.see(grants, data, ch.lane.into());
                    ch.lane = 0;
                }
                ch.regs[2] -= count;
                ch.regs[1] = a.wrapping_add(16 * count);
                if inline || n == 8 && ring {
                    ch.regs[1] = self.dmac.wrap(ch.regs[1]);
                }
                grants += count;
            }
            if ch.regs[2] == 0 && (mode != 1 || ch.end) {
                return (grants, true);
            }
        }
        (grants, false)
    }

    /// Each grant drains one PATH3 quadword and refills the FIFO.
    pub fn stream_path3(&mut self, grants: u32) {
        let addr = self.dmac.ch[2].regs[1];
        let (ram, scratch) = (self.ram.as_slice(), self.scratch.as_slice());
        self.gif.stream_fifo(&mut self.gs, grants, |i, count| {
            dma_span(ram, scratch, addr.wrapping_add(16 * i), count)
        });
        self.dmac.finish_stream(2, grants);
        #[cfg(feature = "ps2-metrics")]
        {
            self.metrics.dma[2] += u64::from(grants);
            self.metrics.grouped[2] += u64::from(grants);
        }
    }

    /// Each grant moves one quadword from inside a VIF packet.
    pub fn stream_vif<const N: usize>(&mut self, grants: u32) {
        let addr = self.dmac.ch[N].regs[1];
        let (ram, scratch) = (self.ram.as_slice(), self.scratch.as_slice());
        let mut i = 0;
        while i < grants {
            let data = dma_span(ram, scratch, addr.wrapping_add(16 * i), grants - i);
            if N == 0 {
                self.vif[0].stream(&mut self.vu0, &mut self.gif, &mut self.gs, data);
            } else {
                self.vif[1].stream(&mut self.vu1, &mut self.gif, &mut self.gs, data);
            }
            i += data.len() as u32 / 16;
        }
        self.dmac.finish_stream(N, grants);
        #[cfg(feature = "ps2-metrics")]
        {
            self.metrics.dma[N] += u64::from(grants);
            self.metrics.grouped[N] += u64::from(grants);
            if N == 1 && self.vu1_running() {
                self.metrics.concurrent_unpack += u64::from(grants);
            }
        }
    }

    /// Give every eligible channel a bus grant per two cycles. Return
    /// whether any of them could use one.
    pub fn service_dma(&mut self, ticks: u32) -> bool {
        let mut moved = false;
        for _ in 0..ticks.div_ceil(2) {
            moved |= self.dma_grant();
        }
        moved
    }

    fn dma_grant(&mut self) -> bool {
        let mut moved = false;
        // Take one snapshot for this grant. A tag changes eligibility
        // on the next grant, independent of channel iteration order.
        let mut served = self.dmac.served();
        if served & 0x300 != 0 && self.dmac.global[0] & 2 == 0 {
            served &= 0x300;
        }
        for n in channels(served) {
            // A stalled channel cannot use its first grant. In particular
            // an empty SIF0 destination can stay armed for entire fields.
            // Keep zero-length completions eligible even with an empty FIFO.
            if n <= 1 && self.vif_dma_blocked(n)
                || n == 2 && self.gif.full()
                || !self.dmac.can_use_bus(n, &self.iop.sif, &self.ipu)
            {
                continue;
            }
            moved = true;
            let mut ch = self.dmac.ch[n];
            if n == 1 && ch.regs[2] == 0 && ch.lane == 0 && self.predicting() {
                self.predict_vu1(false);
            }
            let mode = ch.regs[0] >> 2 & 3;
            let from = matches!(n, 3 | 5 | 8);
            let sq = self.dmac.global[3];
            let ring = self.dmac.ring(n);
            let drain = ring && n != 8 && mode == 1;
            let producer = self.dmac.ch[8].regs[1];
            'grant: {
                if n <= 1 && ch.lane == TAG_WORD {
                    self.vif_word(n, ch.burst);
                    ch.lane = 0;
                    ch.burst = 0;
                } else if ch.regs[2] == 0 && mode == 1 && !ch.end {
                    if drain && ch.regs[3] == producer {
                        self.dmac.global[1] |= 1 << 14;
                        break 'grant;
                    }
                    let tag = match n {
                        5 => {
                            let Some(v) = self.iop.sif.to_ee.pop() else {
                                break 'grant;
                            };
                            v
                        }
                        8 => {
                            let v = self.dma_read(ch.regs[8] | 1 << 31);
                            ch.regs[8] = ch.regs[8].wrapping_add(16);
                            v
                        }
                        _ => self.dma_read(ch.regs[3]),
                    };
                    if n == 6 && ch.regs[0] & 64 != 0 && !self.iop.sif.to_iop.push(tag >> 64) {
                        break 'grant;
                    }
                    if n == 9 && ch.regs[0] & 64 != 0 {
                        // SPR_TO with TTE reserves one full quadword in
                        // scratchpad for each tag, even a zero-length END.
                        self.dma_write(ch.regs[8] | 1 << 31, tag);
                        ch.regs[8] = ch.regs[8].wrapping_add(16) & 16383;
                    }
                    if matches!(n, 0..=2 | 8 | 9) && super::debug_env("OBELISK_PS2_DMATAG") {
                        eprintln!(
                            "DMA{n} tag={:#010x} {tag:032x} chcr={:#010x} sadr={:#06x}",
                            ch.regs[3], ch.regs[0], ch.regs[8]
                        );
                    }
                    if let Some(priority) = tag_priority(tag) {
                        self.dmac.global[2] = self.dmac.global[2] & !PCE | priority;
                        self.dmac.refresh_eligibility();
                    } else if tag & (1 << 26) != 0 {
                        emu_common::probe::gap("DMAC-reserved-PCE", n as u32);
                    }
                    ch.tag(tag, from);
                    if drain {
                        ch.regs[3] = self.dmac.wrap(ch.regs[3]);
                        if ch.regs[2] != 0 && !ch.reference_tag() {
                            ch.regs[1] = self.dmac.wrap(ch.regs[1]);
                        }
                    }
                    if n <= 1 && ch.regs[0] & 64 != 0 {
                        self.vif_word(n, (tag >> 64) as u32);
                        if self.vif_blocked(n) {
                            ch.lane = TAG_WORD;
                            ch.burst = (tag >> 96) as u32;
                            break 'grant;
                        }
                        self.vif_word(n, (tag >> 96) as u32)
                    }
                } else if ch.regs[2] != 0 {
                    let a = ch.regs[1];
                    // Only inline payloads consume the ring. REF, REFE and
                    // REFS may read external data while the ring is empty.
                    let inline = drain && !ch.reference_tag();
                    if drain && (if inline { a } else { ch.regs[3] }) == producer {
                        self.dmac.global[1] |= 1 << 14;
                        if inline {
                            break 'grant;
                        }
                    }
                    let v = self.dma_read(a);
                    match n {
                        1 if ch.regs[0] & 1 == 0 => {
                            let value =
                                self.gs.download() as u128 | (self.gs.download() as u128) << 64;
                            self.dma_write(a, value);
                        }
                        // Keep lockstep independent of the packet decoder even
                        // for one grant. It must see each word and IRQ edge.
                        0 | 1
                            if ch.lane == 0
                                && !self.lockstep()
                                && self.vif[n].payload_grants() != 0 =>
                        {
                            if n == 0 {
                                self.vif[0].payload(&mut self.vu0, &mut self.gif, &mut self.gs, v);
                            } else {
                                self.claim_vu1(128);
                                self.vif[1].payload(&mut self.vu1, &mut self.gif, &mut self.gs, v);
                            }
                        }
                        0 | 1 => {
                            // A launch or flush can stall between any two
                            // words, even FLUSH and MSCNT in one quadword.
                            while ch.lane < 4 {
                                let word = (v >> (32 * ch.lane)) as u32;
                                if self.vif[n].stalled() && mode == 0 {
                                    if !self.vif[n].enqueue(n, word) {
                                        break 'grant;
                                    }
                                } else if self.vif_blocked(n) {
                                    break 'grant;
                                } else {
                                    self.vif_word(n, word);
                                }
                                ch.lane += 1;
                            }
                            ch.lane = 0;
                        }
                        2 => {
                            self.gif.enqueue(v);
                        }
                        3 => {
                            let Some(q) = self.ipu.pop() else {
                                break 'grant;
                            };
                            self.dma_write(a, q)
                        }
                        4 => {
                            if !self.ipu.push(v) {
                                break 'grant;
                            }
                        }
                        5 => {
                            let Some(q) = self.iop.sif.to_ee.pop() else {
                                break 'grant;
                            };
                            self.dma_write(a, q)
                        }
                        6 => {
                            if !self.iop.sif.to_iop.push(v) {
                                break 'grant;
                            }
                        }
                        8 | 9 => {
                            let spr = ch.regs[8] | 1 << 31;
                            if n == 8 {
                                self.dma_write(a, self.dma_read(spr))
                            } else {
                                self.dma_write(spr, v)
                            }
                            ch.regs[8] = ch.regs[8].wrapping_add(16) & 16383
                        }
                        _ => {
                            self.dmac.global[1] |= 0x8000;
                            break 'grant;
                        }
                    }
                    #[cfg(feature = "ps2-metrics")]
                    {
                        if n == 1 && self.vu1_running() {
                            self.metrics.concurrent_unpack += 1;
                        }
                        self.metrics.dma[n] += 1;
                    }
                    ch.regs[2] -= 1;
                    ch.regs[1] = a.wrapping_add(16);
                    if inline || n == 8 && ring {
                        ch.regs[1] = self.dmac.wrap(ch.regs[1]);
                    }
                    if mode == 2 {
                        ch.burst = ch.burst.wrapping_add(1);
                        if ch.burst == sq >> 16 & 255 {
                            ch.burst = 0;
                            ch.regs[1] = ch.regs[1].wrapping_add((sq & 255) * 16)
                        }
                    }
                }
                if ch.regs[2] == 0 && (mode != 1 || ch.end) {
                    ch.regs[0] &= !256;
                    self.dmac.armed &= !(1 << n);
                    self.dmac.global[1] |= 1 << n;
                }
            }
            self.dmac.ch[n] = ch
        }
        moved
    }
}

#[test]
fn source_tags_and_return_stack() {
    let mut c = Channel::default();
    let tag = |id: u128| 0x2000 << 32 | id << 28 | 3;
    for (id, data, next, end) in [
        (0, 0x2000, 0x110, true),
        (1, 0x110, 0x140, false),
        (2, 0x110, 0x2000, false),
        (3, 0x2000, 0x110, false),
        (4, 0x2000, 0x110, false),
        (7, 0x110, 0x100, true),
    ] {
        c.regs[3] = 0x100;
        c.tag(tag(id), false);
        assert_eq!((c.regs[1], c.regs[3], c.end), (data, next, end));
    }
    c.regs[3] = 0x100;
    c.tag(tag(5), false);
    assert_eq!(c.regs[3], 0x2000);
    c.tag(tag(6), false);
    assert_eq!(c.regs[3], 0x140);
    assert!(!c.end);
    c.tag(tag(6), false);
    assert!(c.end);
}

#[test]
fn spr_to_tag_transfer_keeps_referenced_payloads_aligned_across_wrap() {
    for tte in [false, true] {
        let mut m = super::Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        let first = 0x11223344_55667788_00000200_30000001;
        let second = 0x88776655_44332211_00000400_30000001;
        let end = 0x70000000;
        b.dma_write(0x100, first);
        b.dma_write(0x110, second);
        b.dma_write(0x120, end);
        b.dma_write(0x200, 0xaa);
        b.dma_write(0x400, 0xbb);
        b.dmac.reg(0xd480, Some(0x3ff0));
        b.dmac.reg(0xd430, Some(0x100));
        b.dmac.reg(0xd400, Some(if tte { 0x144 } else { 0x104 }));
        b.service_dma(10);
        let actual = [0x3ff0, 0, 16, 32, 48].map(|a| b.dma_read(0x80000000 | a));
        assert_eq!(
            actual,
            if tte {
                [first, 0xaa, second, 0xbb, end]
            } else {
                [0xaa, 0xbb, 0, 0, 0]
            }
        );
        assert_eq!(b.dmac.reg(0xd480, None), if tte { 64 } else { 16 });
        assert_eq!(b.dmac.reg(0xd400, None) & 256, 0);
        assert_ne!(b.dmac.reg(0xe010, None) & (1 << 9), 0);
    }
}

#[test]
fn suspended_ipu_chain_preserves_the_tag_and_stops_after_refe() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    // REF, REFE, then a stale REF from a previous trip around the ring.
    b.dma_write(0x100, 0x00000200_30000002);
    b.dma_write(0x110, 0x00000220_00000002);
    b.dma_write(0x120, 0x00000240_30000002);
    b.dmac.reg(0xb430, Some(0x100));
    b.dmac.reg(0xb400, Some(0x105));
    for (tag, next) in [(0x30000000, 0x110), (0, 0x120)] {
        b.service_dma(4);
        b.dmac.enable(Some(b.dmac.enable | 1 << 16));
        let saved = b.dmac.reg(0xb400, Some(5));
        assert_eq!(saved, tag | 5);
        assert_eq!(b.dmac.reg(0xb430, None), next);
        assert_eq!(b.dmac.reg(0xb420, None), 1);
        b.dmac.reg(0xb400, Some(saved | 256));
        b.dmac.enable(Some(b.dmac.enable & !(1 << 16)));
        b.service_dma(2);
    }
    b.service_dma(8);
    assert_eq!(b.dmac.reg(0xb400, None), 5);
    assert_eq!(b.dmac.reg(0xb410, None), 0x240);
    assert_eq!(b.dmac.reg(0xb430, None), 0x120);
    assert_ne!(b.dmac.reg(0xe010, None) & 16, 0);
    assert_eq!(b.ipu.reg(2, None), 4 << 8);
}

#[test]
fn resumed_chain_uses_the_restored_tag_only_for_a_pending_payload() {
    let mut d = Dmac::default();
    for (base, ctrl, qwc, end) in [
        (0xb400, 0x105, 0, false),      // Fresh chain, fetch the first tag
        (0xb400, 0x70000105, 1, true),  // END
        (0xb400, 0x30000105, 1, false), // REFE extended to REF
        (0xb400, 0xb0000105, 1, false), // IRQ without TIE
        (0xb400, 0xb0000185, 1, true),  // IRQ with TIE
        (0xc000, 0x104, 1, false),      // Destination tag ID 0
    ] {
        d.reg(base + 32, Some(qwc));
        d.reg(base, Some(ctrl));
        assert_eq!(d.ch[if base == 0xc000 { 5 } else { 4 }].end, end);
    }
}

#[test]
fn blocked_ipu_payloads_sleep_until_the_fifo_changes() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xb020, Some(1));
    b.dmac.reg(0xb000, Some(256));
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));
    b.dmac.reg(0xb420, Some(9));
    b.dmac.reg(0xb400, Some(257));
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    b.service_dma(18);
    assert_eq!(b.dmac.reg(0xb420, None), 1);
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));
    b.ipu.reg(0, Some(0x40000000)); // FDEC pulls data into the bit window
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    b.service_dma(2);
    assert_eq!(b.dmac.reg(0xb420, None), 0);
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));
}

#[test]
fn vif_launch_waits_only_for_a_running_program() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    // MSCAL followed by STCYCL, first in a payload, then in an END tag
    // with tag transfer enabled and no payload to keep the channel busy.
    for (ctrl, packet, qwc) in [
        (0x101, 0x01000101_14000000, 1),
        (0x145, 0x01000101_14000000_00000000_70000000, 0),
    ] {
        for busy in [false, true] {
            b.vu1.running = busy;
            b.vif[1].regs[4] = 0;
            b.dma_write(0x100, packet);
            b.dmac.reg(0xe010, Some(2));
            b.dmac.reg(0x9010, Some(0x100));
            b.dmac.reg(0x9020, Some(qwc));
            b.dmac.reg(0x9030, Some(0x100));
            b.dmac.reg(0x9000, Some(ctrl));
            b.service_dma(8);
            assert!(b.vu1.running);
            if busy {
                // The launch waits for the program, and so do later words.
                assert_eq!(b.vif[1].regs[4], 0);
                assert_ne!(b.dmac.reg(0x9000, None) & 256, 0);
                assert_eq!(b.dmac.reg(0xe010, None) & 2, 0);
                b.vu1.running = false;
                b.service_dma(2);
                assert!(b.vu1.running);
                b.service_dma(6);
            }
            // The program runs beside the rest of the stream.
            assert_eq!(b.vif[1].regs[4], 0x101);
            assert_eq!(b.dmac.ch[1].lane, 0);
            assert_eq!(b.dmac.reg(0x9000, None) & 256, 0);
            assert_eq!(b.dmac.reg(0xe010, None) & 2, 2);
            b.vu1.running = false;
        }
    }
}

#[test]
fn vif_flush_waits_for_drawing_and_flusha_includes_pending_path_three() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let ad = (14u128 << 64) | (1 << 60) | 0x8001;
    for path in [1, 2] {
        assert!(!b.gif.push(&mut b.gs, path, ad));
        b.vif_word(1, 0x10000000); // FLUSHE
        assert!(!b.vif_blocked(1));
        b.vif_word(1, 0x11000000); // FLUSH
        assert!(b.vif_blocked(1));
        assert!(b.gif.push(&mut b.gs, path, 0x61 << 64));
        assert!(!b.vif_blocked(1));
    }
    b.gif.enqueue(ad);
    assert!(!b.vif_blocked(1));
    b.vif_word(1, 0x13000000); // FLUSHA
    assert!(b.vif_blocked(1));
    b.gif.mask = true;
    assert!(!b.vif_blocked(1));
    b.gif.mask = false;
    b.gif.drain_one(&mut b.gs);
    b.gif.mask = true;
    assert!(b.vif_blocked(1));
    b.gif.enqueue(0x61 << 64);
    b.gif.drain_one(&mut b.gs);
    assert!(!b.vif_blocked(1));
}

#[test]
fn masked_path_three_fills_then_resumes_in_order_after_vif_unmasks_it() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.vif_word(1, 0x06008000);
    // A stream can wait on GIF_STAT.FQC before starting the VIF1
    // chain that unmasks PATH3. Place FINISH across the FIFO wrap.
    for n in 0..15 {
        b.dma_write(n * 16, 0x8000); // empty EOP
    }
    b.dma_write(15 * 16, (14u128 << 64) | (1 << 60) | 0x8001);
    b.dma_write(16 * 16, 0x61 << 64);
    b.dmac.reg(0xa020, Some(17));
    b.dmac.reg(0xa000, Some(0x101));
    b.service_dma(40);
    assert_eq!(b.gif.status() >> 24, 16);
    assert_eq!(b.dmac.reg(0xa020, None), 1);
    assert_eq!(b.dmac.reg(0xa010, None), 16 * 16);
    assert!(!b.gif.can_drain());
    b.gif.drain_one(&mut b.gs);
    assert_eq!(b.gif.status() >> 24, 16);

    b.vif_word(1, 0x06000000);
    b.gif.drain_one(&mut b.gs);
    b.service_dma(2);
    assert_eq!(b.dmac.reg(0xa000, None) & 256, 0);
    assert_eq!(b.gif.status() >> 24, 16);
    assert!(b.gif.can_drain());
    for _ in 0..15 {
        b.gif.drain_one(&mut b.gs);
    }
    assert_eq!(b.gs.csr & 2, 0);
    assert_eq!(b.gif.status() >> 24, 1);
    b.gif.drain_one(&mut b.gs);
    assert_eq!(b.gs.csr & 2, 2);
    assert_eq!(b.gif.status(), 0);
}

#[test]
fn direct_waits_for_path_one_and_mask_blocks_path_three() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.vif_word(1, 0x06008000);
    assert!(!b.gif.ready(3));
    let ad = (14u128 << 64) | (1 << 60) | 0x8001;
    assert!(!b.gif.push(&mut b.gs, 1, ad));
    let words = [
        0x50000002u32,
        0x8001,
        0x10000000,
        14,
        0,
        0,
        0,
        0x61,
        0,
        0,
        0,
        0,
    ];
    for (dst, w) in b
        .ram
        .as_mut_slice()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words)
    {
        dst.copy_from_slice(&w.to_le_bytes())
    }
    b.dmac.reg(0x9020, Some(3));
    b.dmac.reg(0x9000, Some(257));
    b.service_dma(32);
    assert_eq!(b.dmac.ch[1].lane, 1);
    assert_eq!(b.dmac.ch[1].regs[2], 3);
    assert!(b.gif.push(&mut b.gs, 1, 15 << 64));
    b.service_dma(32);
    assert_eq!(b.dmac.ch[1].regs[2], 0);
    assert_eq!(b.gs.csr & 2, 2);
    assert!(!b.gif.ready(3));
    b.vif_word(1, 0x06000000);
    assert!(b.gif.ready(3));
}

#[test]
fn mfifo_waits_for_inline_data_across_wrap_and_preserves_external_refs() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1 | 2 << 2)); // SPR_FROM -> VIF1
    b.dmac.reg(0xe040, Some(0x30));
    b.dmac.reg(0xe050, Some(0x100));
    b.dmac.reg(0xd010, Some(0x130));
    b.dmac.reg(0x9030, Some(0x130));
    b.dmac.reg(0x9000, Some(0x105));
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    b.service_dma(2);
    assert_ne!(b.dmac.reg(0xe010, None) & (1 << 14), 0);
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));
    b.dmac.reg(0xe010, Some(1 << 14));
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));

    // A CNT tag in the last slot points to one quadword at the start.
    b.dma_write(0x80000000, 0x10000001);
    b.dma_write(0x80000010, 0x01000102);
    b.dma_write(0x80000020, 0x00000200_00000002);
    b.dma_write(0x200, 0x01000304);
    b.dma_write(0x210, 0x01000506);
    b.dmac.reg(0xd020, Some(1));
    b.dmac.reg(0xd000, Some(256));
    b.service_dma(2);
    b.service_dma(6);
    assert_eq!(b.dmac.reg(0x9010, None), 0x100);
    assert_eq!(b.dmac.reg(0x9030, None), 0x100);
    assert_eq!(b.dmac.reg(0x9020, None), 1);
    assert_eq!(b.vif[1].regs[4], 0);
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));

    b.dmac.reg(0xd020, Some(2));
    b.dmac.reg(0xd000, Some(256));
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    b.service_dma(4);
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    b.service_dma(2);
    assert_eq!(b.vif[1].regs[4], 0x102);
    assert_eq!(b.dmac.reg(0x9030, None), 0x110);
    b.service_dma(2);
    assert!(b.dmac.active(&b.iop.sif, &b.ipu));
    assert_eq!(b.dmac.reg(0x9030, None), 0x120);
    b.service_dma(6);
    assert_eq!(b.vif[1].regs[4], 0x506);
    assert_eq!(b.dmac.reg(0x9010, None), 0x220);
    assert_eq!(b.dmac.reg(0x9000, None) & 256, 0);
}

#[test]
fn vif_interrupt_stops_the_decoder_but_dma_can_finish() {
    use cpu_r5900::EeBus;
    for (channel, dma, vif) in [(0, 0x8000, 0x10003800), (1, 0x9000, 0x10003c00)] {
        let mut m = super::Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        // STMASK with I set, mask payload, STCYCL and NOP.
        b.dma_write(0x100, 0x01000102_11112222_a0000000);
        b.dmac.reg(dma + 16, Some(0x100));
        b.dmac.reg(dma + 32, Some(1));
        b.dmac.reg(dma, Some(0x101));
        b.service_dma(16);
        assert_eq!(b.vif[channel].regs[7], 0x11112222);
        assert_eq!(b.vif[channel].regs[4], 0);
        assert_eq!(b.vif[channel].regs[0] & 0xc00, 0xc00);
        assert_eq!(b.dmac.ch[channel].lane, 0);
        assert_eq!(b.dmac.reg(dma, None) & 256, 0);
        assert_eq!(b.dmac.reg(dma + 16, None), 0x110);
        assert_eq!(b.load(vif, 4).unwrap() & 0xc03, 0xc02);
        // Reusing the DMA source cannot alter data already in the FIFO.
        b.dma_write(0x100, 0);
        let bit = 1 << (4 + channel);
        assert_ne!(b.regs.stat & bit, 0);
        assert!(b.store(0x1000f000, 4, u128::from(bit)));
        b.service_dma(16);
        assert_eq!(b.vif[channel].regs[4], 0);
        assert_eq!(b.regs.stat & bit, 0);
        assert!(b.store(vif + 16, 4, 8));
        assert!(b.service_vif());
        assert_eq!(b.vif[channel].regs[0] & 0xc00, 0);
        assert_eq!(b.vif[channel].regs[4], 0x102);
        assert_eq!(b.dmac.reg(dma, None) & 256, 0);
        assert_ne!(b.dmac.reg(0xe010, None) & (1 << channel), 0);
    }
}

#[test]
fn masked_vif_interrupts_and_interrupting_marks_allow_following_words() {
    use cpu_r5900::EeBus;
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    assert!(b.store(0x10003c20, 4, 1));
    b.vif_word(1, 0x81000101);
    assert_eq!(b.vif[1].regs[4], 0x101);
    assert_eq!(b.vif[1].regs[0] & 0xc00, 0);
    assert_eq!(b.regs.stat & 32, 0);
    assert!(b.store(0x10003c20, 4, 0));
    b.vif_word(1, 0x87000023);
    assert_eq!(b.vif[1].regs[3], 0x23);
    assert_eq!(b.vif[1].regs[0] & 0xc40, 0x840);
    assert!(b.store(0x10003c30, 4, 0x4567));
    assert_eq!(b.vif[1].regs[3], 0x4567);
    assert_eq!(b.vif[1].regs[0] & 0xc40, 0x800);
    assert_ne!(b.regs.stat & 32, 0);
    assert!(!b.vif_blocked(1));
    assert!(b.store(0x1000f000, 4, 32));
    b.vif_word(1, 0x01000203);
    assert_eq!(b.vif[1].regs[4], 0x203);
    assert_eq!(b.regs.stat & 32, 0);
}

#[test]
fn sif0_waits_for_each_tag_and_payload_but_completes_empty_transfers() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xc000, Some(256));
    b.service_dma(2);
    assert_eq!(b.dmac.armed, 0);
    b.dmac.reg(0xe010, Some(32));
    b.dmac.reg(0xc000, Some(260));
    b.service_dma(64);
    assert_eq!(b.dmac.armed, 32);
    assert!(b.iop.sif.to_ee.push(0x00000100_70000001));
    b.service_dma(64);
    assert_eq!(b.dmac.reg(0xc020, None), 1);
    b.service_dma(64);
    assert_eq!(b.dmac.reg(0xe010, None), 0);
    assert!(b.iop.sif.to_ee.push(0x123456789));
    b.service_dma(2);
    assert_eq!(b.dma_read(0x100), 0x123456789);
    assert_eq!(b.dmac.armed, 0);
    assert_eq!(b.dmac.reg(0xe010, None), 32);
}

#[test]
fn armed_channels_follow_stop_restore_and_completion() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xd400, Some(256));
    b.dmac.reg(0x9000, Some(257));
    b.dmac.reg(0xa000, Some(257));
    b.dmac.reg(0xa000, Some(0));
    assert_eq!(b.dmac.armed, 0x202);
    let mut bytes = [0; 512];
    b.dmac.state(&mut Stream::Write(&mut bytes)).unwrap();
    b.dmac.reg(0xd400, Some(0));
    assert!(!b.dmac.spr_burst());
    b.dmac.state(&mut Stream::Read(&bytes)).unwrap();
    assert!(b.dmac.spr_burst());
    b.service_dma(0);
    assert_eq!(b.dmac.armed, 0x202);
    b.service_dma(2);
    assert_eq!(b.dmac.armed, 2);
    b.service_dma(2);
    assert_eq!(b.dmac.armed, 0);
    assert_eq!(b.dmac.reg(0xe010, None), 0x202);
}

#[test]
fn scratchpad_ports_use_aligned_local_offsets_and_main_ram_addresses() {
    let mut dma = Dmac::default();
    for base in [0xd000, 0xd400] {
        dma.reg(base + 0x80, Some(0x8123c027));
        dma.reg(base + 0x10, Some(0x8000010f));
        assert_eq!(dma.reg(base + 0x80, None), 0x20);
        assert_eq!(dma.reg(base + 0x10, None), 0x100);
    }
    // Other channels can select scratchpad with MADR bit 31.
    assert_eq!(dma.reg(0x9010, Some(0x80000100)), 0x80000100);
}

#[test]
fn source_end_tag_stays_at_tadr_while_madr_moves_to_the_payload() {
    let mut channel = Channel::default();
    channel.regs[3] = 0x120;
    channel.tag(0x70000000, false);
    assert!(channel.end);
    assert_eq!(channel.regs[1], 0x130);
    assert_eq!(channel.regs[3], 0x120);
}

#[test]
fn vif_prediction_follows_tag_payloads_and_bounds_empty_cycles() {
    let mut dmac = Dmac::default();
    let mut ram = [0u8; 128];
    let mut scratch = [0u8; 16384];
    let mut out = Vec::with_capacity(64);
    // REF points to scratch, END has inline data.
    ram[0..8].copy_from_slice(&0x80000010_30000001u64.to_le_bytes());
    ram[8..16].fill(1);
    scratch[16..32].fill(2);
    ram[16..20].copy_from_slice(&0x70000001u32.to_le_bytes());
    ram[24..32].fill(3);
    ram[32..48].fill(4);
    dmac.reg(0x9000, Some(0x145));
    dmac.preview_vif1(&ram, &scratch, &mut out);
    assert_eq!(
        out,
        [[1; 8], [2; 8], [2; 8], [3; 8], [4; 8], [4; 8]].concat()
    );
    assert_eq!(dmac.reg(0x9030, None), 0);
    assert_eq!(dmac.reg(0x9020, None), 0);
    // A NEXT tag that jumps to itself without transferring any words.
    ram[0..8].copy_from_slice(&0x20000000u64.to_le_bytes());
    dmac.reg(0x9000, Some(0x105));
    dmac.preview_vif1(&ram, &scratch, &mut out);
    assert!(out.is_empty());
}

#[test]
fn vif_prediction_stops_at_mfifo_producer_across_wrap() {
    let mut dmac = Dmac::default();
    let mut ram = [0u8; 512];
    let scratch = [0u8; 16384];
    let mut out = Vec::with_capacity(128);
    dmac.reg(0xe000, Some(1 | 2 << 2));
    dmac.reg(0xe040, Some(0x30));
    dmac.reg(0xe050, Some(0x100));
    dmac.reg(0x9030, Some(0x120));
    dmac.reg(0x9000, Some(0x105));
    // Three inline words wrap, but only two are ready.
    ram[0x120..0x124].copy_from_slice(&0x70000003u32.to_le_bytes());
    ram[0x130..0x140].fill(1);
    ram[0x100..0x110].fill(2);
    ram[0x110..0x120].fill(3);
    dmac.reg(0xd010, Some(0x110));
    dmac.preview_vif1(&ram, &scratch, &mut out);
    assert_eq!(out, [[1; 16], [2; 16]].concat());
    assert_eq!(dmac.reg(0x9030, None), 0x120);
    dmac.reg(0xd010, Some(0x120));
    dmac.preview_vif1(&ram, &scratch, &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_burst_can_acknowledge_masked_completions_on_idle_channels() {
    use cpu_r5900::EeBus;
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    const STAT: u32 = 0x1000e010;
    const SPR: u32 = 1 << 9;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xe020, Some(SPR));
    for enabled in [true, false] {
        b.dmac.reg(0xd420, Some(1));
        b.dmac.reg(0xd400, Some(0x100));
        assert!(b.dmac.armed(9));
        assert!(!b.burst_store(STAT, SPR, 21));
        b.service_dma(1);
        assert!(!b.dmac.armed(9));
        assert!(b.dmac.condition());
        if enabled {
            b.dmac.reg(0xe010, Some(SPR << 16));
            assert!(b.dmac.irq());
            assert!(!b.burst_store(STAT, SPR, 0));
            assert!(b.dmac.irq());
            b.dmac.reg(0xe010, Some(SPR << 16));
        }
        assert!(!b.dmac.irq());
        b.dmac.reg(0x9000, Some(0x101));
        // Mixing a live source with an idle one must be all or nothing.
        for value in [SPR | 2, SPR | 0x4000, SPR | 0x8000, SPR | SPR << 16] {
            assert!(!b.burst_store(STAT, value, 23));
            assert_eq!(b.dmac.reg(0xe010, None), SPR);
        }
        b.lockstep = true;
        assert!(!b.burst_store(STAT, SPR, 23));
        b.lockstep = false;
        assert!(b.burst_store(STAT, SPR, 23));
        assert!(!b.dmac.condition());
        assert_eq!(b.dmac.reg(0xe010, None), 0);
        b.dmac.reg(0x9000, Some(0));
    }
}

#[test]
fn repeating_an_enabled_dma_clear_is_safe_only_until_the_next_start() {
    use cpu_r5900::EeBus;
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    const STAT: u32 = 0x1000e010;
    const SPR: u32 = 1 << 9;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xe010, Some(SPR << 16));
    assert!(b.burst_store(STAT, SPR, 16));
    assert_eq!(b.dmac.reg(0xe010, None), SPR << 16);
    b.dmac.reg(0xd420, Some(1));
    b.dmac.reg(0xd400, Some(0x100));
    // The completion can have arrived in the time the EE ran ahead.
    assert!(!b.burst_store(STAT, SPR, 16));
    b.service_dma(1);
    assert!(b.dmac.irq());
    assert!(!b.burst_store(STAT, SPR | 1, 16));
    assert!(b.dmac.irq());
    b.dmac.reg(0xe010, Some(SPR));
    assert!(b.burst_store(STAT, SPR, 16));
    assert!(!b.dmac.irq());
}

#[test]
fn priority_suspends_an_armed_scratchpad_without_taking_the_ee_bus() {
    use cpu_r5900::EeBus;
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let spr = 1 << 8;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xe020, Some(1 << 31 | spr));
    b.dmac.reg(0xd010, Some(0x300));
    b.dmac.reg(0xd020, Some(1));
    b.dmac.reg(0xd000, Some(0x100));
    b.dma_write(1 << 31, 42);
    assert!(b.dmac.armed(8));
    assert!(!b.dmac.spr_burst());
    assert!(!b.dmac.active(&b.iop.sif, &b.ipu));
    assert!(!b.service_dma(2));
    assert_eq!(b.dma_read(0x300), 0);
    assert_eq!(b.dmac.reg(0xd020, None), 1);
    assert!(!b.dmac.condition());
    // Changing which channels can run requires a new scheduler window.
    assert!(!b.burst_store(0x1000e020, spr, 5));
    assert_eq!(b.dmac.reg(0xe020, None), 1 << 31 | spr);
    b.dmac.reg(0xe020, Some(1 << 31 | spr << 16 | spr));
    assert!(b.dmac.spr_burst());
    assert!(b.service_dma(2));
    assert_eq!(b.dma_read(0x300), 42);
    assert!(!b.dmac.armed(8));
    assert!(b.dmac.condition());
    b.dmac.reg(0xe020, Some(spr));
    assert!(!b.burst_store(0x1000e020, 1 << 31, 0));
}

#[test]
fn priority_tag_suspends_then_releases_a_different_channel_on_following_grants() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // VIF0 supplies a CNT tag with PCE=11, one NOP payload and an
    // empty END with PCE=10. Only VIF0 has its CDE bit set.
    b.dma_write(0x100, 0x1c000001);
    b.dma_write(0x120, 0x78000000);
    b.dmac.reg(0xe000, Some(3));
    b.dmac.reg(0xe020, Some(1 << 16 | 2));
    b.dmac.reg(0x8030, Some(0x100));
    b.dmac.reg(0x8000, Some(0x105));
    b.dmac.reg(0x9010, Some(0x400));
    b.dmac.reg(0x9020, Some(12));
    b.dmac.reg(0x9000, Some(0x101));
    b.dmac.reg(0xa020, Some(12));
    b.dmac.reg(0xa000, Some(0x101));
    let reach = b.reach(0, 8, None);
    assert_eq!((reach.grants, reach.end), (0, false));
    assert!(b.service_dma(2));
    assert_eq!(b.dmac.reg(0xe020, None), 0x80010002);
    assert_eq!(b.dmac.reg(0x9020, None), 11);
    assert_eq!(b.dmac.reg(0xa020, None), 11);
    assert_eq!(b.dmac.served(), 1);
    assert_eq!(b.dmac.stream_words(1), 0);
    assert_eq!(b.dmac.stream_words(2), 0);
    assert_eq!(b.reach(0, 8, None).grants, 1);
    assert!(b.service_dma(4));
    assert_eq!(b.dmac.reg(0xe020, None), 0x10002);
    assert_eq!(b.dmac.served(), 6);
    assert_eq!(b.dmac.reg(0x9020, None), 11);
    assert_eq!(b.dmac.reg(0xa020, None), 11);
    assert!(b.service_dma(2));
    assert_eq!(b.dmac.reg(0x9020, None), 10);
    assert_eq!(b.dmac.reg(0xa020, None), 10);
}

#[test]
fn priority_destination_tags_keep_the_completion_selector() {
    // SPR_FROM takes destination tags from scratchpad, not TADR.
    for (before, pce, after) in [(0, 3, 1), (1, 2, 0), (1, 0, 1), (0, 0, 0)] {
        let mut m = super::Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(3));
        b.dmac.reg(0xe020, Some(before << 31 | 0x01000100));
        b.dma_write(1 << 31, 0x70000000 | pce << 26);
        b.dmac.reg(0xd000, Some(0x104));
        assert!(!b.dmac.condition());
        assert!(b.service_dma(2));
        assert!(b.dmac.condition());
        assert_eq!(b.dmac.reg(0xe020, None), after << 31 | 0x01000100);
    }
}

#[test]
fn priority_grant_mask_tracks_controller_writes_and_state_restore() {
    let mut d = Dmac::default();
    for n in [0, 1, 5, 8, 9] {
        d.reg(BASES[n], Some(0x100));
    }
    for control in [0, 1, 3] {
        for suspend in [0, 1 << 16] {
            for cde in [0, 1, 0x1ff, 0x200, 0x3ff] {
                for priority in [0, PCE] {
                    d.reg(0xe000, Some(control));
                    d.enable(Some(0x1201 | suspend));
                    d.reg(0xe020, Some(priority | cde << 16 | 1));
                    let mut expected = 0;
                    for n in 0..10 {
                        if d.armed(n)
                            && control & 1 != 0
                            && suspend == 0
                            && (priority == 0 || cde & 1 << n != 0)
                        {
                            expected |= 1 << n;
                        }
                    }
                    assert_eq!(d.served(), expected);
                    assert_eq!(d.spr_burst(), control == 1 && expected & 0x300 != 0);
                    let mut bytes = [0; 512];
                    d.state(&mut Stream::Write(&mut bytes)).unwrap();
                    d.reg(0xe000, Some(control ^ 1));
                    d.enable(Some(suspend ^ (1 << 16)));
                    d.reg(0xe020, Some(PCE | 1 << 16));
                    d.state(&mut Stream::Read(&bytes)).unwrap();
                    assert_eq!(d.served(), expected);
                    d.reg(0xa000, Some(0x100));
                    let allow = control & 1 != 0 && suspend == 0 && (priority == 0 || cde & 4 != 0);
                    assert_eq!(d.served() & 4 != 0, allow);
                    d.reg(0xa000, Some(0));
                    assert_eq!(d.served(), expected);
                }
            }
        }
    }
}

#[test]
fn mfifo_lookahead_guards_and_previews_the_wrapped_addresses() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(9));
    b.dmac.reg(0xe040, Some(0x70));
    b.dmac.reg(0xe050, Some(0x120)); // Bit 5 stays high across the carry.
    b.dmac.reg(0x9010, Some(0x120));
    b.dmac.reg(0x9020, Some(4));
    b.dmac.reg(0x9000, Some(0x70000105)); // END
    b.dmac.reg(0xd010, Some(0x140));
    assert_eq!(b.reach(1, 4, None).grants, 4);
    assert!(b.guards.store(0x140));
    assert!(!b.guards.store(0x160));
    let mut ram = [0; 512];
    ram[0x120..0x140].fill(1);
    ram[0x160..0x180].fill(2);
    let mut out = Vec::with_capacity(64);
    b.dmac.preview_vif1(&ram, &[], &mut out);
    assert_eq!(out, [[1; 32], [2; 32]].concat());

    // SPR_FROM is the producer, so it wraps but cannot stall on its own MADR.
    b.guards.clear();
    b.dmac.reg(0xd010, Some(0x120));
    b.dmac.reg(0xd020, Some(4));
    b.dmac.reg(0xd000, Some(0x100));
    assert_eq!(b.reach(8, 4, None).grants, 4);
    assert!(b.guards.load(0x140));
    assert!(!b.guards.load(0x160));
}
