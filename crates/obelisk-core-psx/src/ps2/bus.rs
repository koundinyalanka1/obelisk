//! Devices between two observations by the EE. DMA channels and PATH3 move
//! one quadword every second EE cycle. VU0, VU1 and PATH1 work every cycle.
//! However long a grant is, they retire in the order of two-cycle grants.
use super::{Board, scheduler::IRQ_LATENCY};
use cpu_r5900::{EeBus, WaitLoop};

// EE code rarely gets this far without a scalar operation. The memory to
// guard takes time to find, so only a full window makes the next one longer.
pub(super) const BURST_LIMIT: u32 = 256;
const STRETCH_LIMIT: u32 = 1024;
// Most microprograms kick or end sooner.
pub(super) const LEAD_LIMIT: u32 = 2048;
// Per-instruction history only. The board horizon, current yield
// penalty and an already due grant still bound the actual run.
const UPLOAD_FLOOR: u32 = 256;
const UPLOAD_RECOVERY: u16 = 32;

/// VU1 executes up to its next kick or its end at once. An access to its
/// memory that does not commute with those cycles takes them back.
pub(super) struct Lead {
    left: u32,
    total: u32,
    event: Result<(), u8>,
    // Halved again and again where the units do share data.
    limit: u32,
    // VU1 has 2048 instruction pairs. A conflict at the start of a
    // recurring loop can be thousands of cycles away from the next one.
    // Keep the history separate from the short-term limit above.
    upload_limit: [u16; 2048],
    upload_pc: Option<usize>,
}
impl Default for Lead {
    fn default() -> Self {
        Self {
            left: 0,
            total: 0,
            event: Ok(()),
            limit: LEAD_LIMIT,
            upload_limit: [LEAD_LIMIT as u16; 2048],
            upload_pc: None,
        }
    }
}

impl Lead {
    // This only limits optional speculation. It never shortens a grant
    // already due and cannot admit a load or store past a failed guard.
    fn window(&mut self, pc: u16, uploading: bool) -> u32 {
        let pc = usize::from(pc) % self.upload_limit.len();
        self.upload_pc = uploading.then_some(pc);
        if uploading {
            self.limit.min(u32::from(self.upload_limit[pc]))
        } else {
            self.limit
        }
    }

    fn upload_conflict(&mut self) {
        if let Some(pc) = self.upload_pc {
            // Aim for the next power of two beyond the useful prefix.
            // Keep enough work to amortize the register snapshot.
            let useful = self.total - self.left;
            let target = (useful.min(LEAD_LIMIT - 1) + 1)
                .next_power_of_two()
                .max(UPLOAD_FLOOR);
            self.upload_limit[pc] = target as u16;
        }
    }

    fn retire(&mut self) {
        if let Some(pc) = self.upload_pc {
            let cap = &mut self.upload_limit[pc];
            if u32::from(*cap) <= self.total {
                // Doubling after even a few successes forgets a conflict
                // before the next DMA packet reaches the same rows.
                *cap = (*cap + UPLOAD_RECOVERY).min(LEAD_LIMIT as u16);
            }
        }
        self.limit = (2 * self.limit).min(LEAD_LIMIT);
    }
}

/// Memory that DMA can reach before the devices catch up with the EE. The
/// EE stops short of it, except to load what DMA itself only reads.
#[derive(Default)]
pub(super) struct Guards {
    // Quadword ranges that DMA reads, then those it writes.
    ranges: [[(u32, u32); 8]; 2],
    len: [usize; 2],
    // Hashed pages. A store checks both kinds, a load only the second.
    pages: [u64; 2],
}

impl Guards {
    pub fn clear(&mut self) {
        self.len = [0; 2];
        self.pages = [0; 2];
    }

    /// Return false once the table is full. Tags and inline payloads are
    /// usually contiguous, so a whole chain often needs one entry.
    pub fn add(&mut self, start: u32, bytes: u32, write: bool) -> bool {
        let kind = usize::from(write);
        let len = self.len[kind];
        let ranges = &mut self.ranges[kind];
        if let Some(r) = ranges[..len].iter_mut().find(|r| r.0 + r.1 == start) {
            r.1 += bytes;
        } else if let Some(r) = ranges.get_mut(len) {
            *r = (start, bytes);
            self.len[kind] += 1;
        } else {
            return false;
        }
        let bits = (start >> 12..=(start + bytes - 1) >> 12)
            .fold(0, |bits, page| bits | WaitLoop::page_bit(page << 12));
        self.pages[0] |= bits;
        if write {
            self.pages[1] |= bits;
        }
        true
    }

    /// The pages to check for each load, and for each store.
    #[inline(always)]
    pub fn pages(&self) -> [u64; 2] {
        [self.pages[1], self.pages[0]]
    }

    // Natural alignment keeps an access inside one quadword.
    fn hit(&self, kind: usize, a: u32) -> bool {
        self.ranges[kind][..self.len[kind]]
            .iter()
            .any(|&(start, bytes)| a.wrapping_sub(start) < bytes)
    }

    #[inline(always)]
    pub fn load(&self, a: u32) -> bool {
        self.pages[1] == 0 || self.pages[1] & WaitLoop::page_bit(a) == 0 || !self.hit(1, a)
    }

    #[inline(always)]
    pub fn store(&self, a: u32) -> bool {
        self.pages[0] & WaitLoop::page_bit(a) == 0 || !(self.hit(0, a) || self.hit(1, a))
    }

    /// DMA writes to some of this memory.
    pub fn replaces(&self, a: u32, bytes: u32) -> bool {
        self.ranges[1][..self.len[1]]
            .iter()
            .any(|&(start, n)| start < a + bytes && a < start + n)
    }

    /// Instructions are fetched without checking each address.
    pub fn fetch(&self, a: u32) -> bool {
        self.pages[1] & WaitLoop::page_bit(a) == 0 || !self.replaces(a & !4095, 4096)
    }
}

impl Board {
    /// Retire every bus grant on its own, without running anything ahead.
    /// This is the reference for the grouped paths and only changes speed.
    pub(super) fn lockstep(&self) -> bool {
        cfg!(any(test, feature = "ps2-debug")) && self.lockstep
    }

    pub(super) fn gs_irq(&self) -> bool {
        self.gs.csr & !(self.gs.imr >> 8) & 31 != 0
    }

    // INT_GS latches the falling edge of the active-low output. The EE
    // may acknowledge INTC_STAT while FINISH is still set in the GS.
    pub(super) fn sample_gs_irq(&mut self) {
        let asserted = self.gs_irq();
        if asserted && !self.regs.gs_asserted {
            self.regs.stat |= 1;
        }
        self.regs.gs_asserted = asserted;
    }

    /// The INTC (bit 0) and DMAC (bit 1) requests to the EE core.
    pub(super) fn requests(&self) -> u32 {
        u32::from(self.regs.stat & self.regs.mask != 0) | u32::from(self.dmac.irq()) << 1
    }

    // A channel, a queued PATH3 word or a held launch needs a bus grant.
    fn bus_active(&self) -> bool {
        self.gif.can_drain()
            || self.dmac.active(&self.iop.sif, &self.ipu)
            || self
                .vif
                .iter()
                .any(|v| v.launching() || v.pending() && !v.stalled())
    }

    // Only VU1 and PATH1 report when they release a held launch.
    fn launch_due(&self) -> bool {
        self.vif[0].launching()
            || self.vif[1].launching() && !self.vif_blocked(1)
            || self.vif.iter().any(|v| v.pending() && !v.stalled())
    }

    /// Something on the EE side of the board can change on its own.
    pub(super) fn active(&self) -> bool {
        self.vu0.running || self.vu1_running() || self.kick.is_some() || self.bus_active()
    }

    /// Upper bound on the EE cycles before the next event that the board
    /// cannot run ahead of, starting `credit` cycles after an IOP cycle.
    /// `until` is the distance to the next line or the end of the field.
    pub(super) fn grant_deadline(&mut self, mut limit: u32, credit: u32, mut until: u32) -> u32 {
        self.guards.clear();
        self.phase = credit & 1;
        self.exact = u32::MAX;
        self.unseen = 0;
        self.issued = 0;
        debug_assert_eq!(self.vu0_done, 0);
        self.raised = [None; 2];
        if self.regs.blank_ticks != 0 {
            limit = limit.min(self.regs.blank_ticks);
            until = until.min(self.regs.blank_ticks);
        }
        if let Some(n) = self.iop.cdvd.ticks_to_read() {
            limit = limit.min(n.saturating_mul(8).saturating_sub(credit).max(1));
        }
        self.busy = self.active();
        // VIF0 can launch VU0 or write its memory under a macro instruction.
        self.vu0_window = if self.dmac.armed(0) || self.vif[0].launching() {
            2 - self.phase
        } else {
            u32::MAX
        };
        limit.min(self.iop_window(credit, until))
    }

    /// Cycles the EE may run ahead of the devices, `lines` being those of
    /// its interrupt inputs that are low and enabled. A request reaches the
    /// core IRQ_LATENCY after it is raised, so the devices can still report
    /// one that far back. Everything else they could show the EE before
    /// then is guarded.
    pub(super) fn burst_window(&mut self, limit: u32, lines: u32) -> u32 {
        if !self.busy {
            return limit;
        }
        let phase = self.phase;
        let bus = 2 - phase;
        // The next queued command can launch a VU or raise another IRQ.
        // An interrupt-held FIFO can now also finish a DMA on this grant.
        if limit <= bus || self.lockstep() || self.vif.iter().any(|v| v.pending() || v.stalled()) {
            return limit.min(bus);
        }
        let mut limit = limit.min(self.stretch);
        let intc = if lines & 1 != 0 { self.regs.mask } else { 0 };
        // PATH1 and the microprograms can signal on the first cycle.
        if intc & 0xc0 != 0 || intc & 1 != 0 && self.gs.imr & 0x300 != 0x300 {
            limit = limit.min(1 + IRQ_LATENCY);
        }
        // The nth bus grant ends this many cycles into the window.
        let tick = |n: u32| (2 * n).saturating_sub(phase);
        // VIF1 may have to sit out the rest of a microprogram.
        let launching = self.vif[1].launching();
        let mut held = 0;
        if (launching || self.dmac.armed(1)) && self.vu1_running() && self.vif[1].awaits_vu() {
            if self.lead.left == 0 && !self.vu1.next_is_kick() {
                self.lead_vu1(0, self.kick.is_some());
            }
            held = (self.lead.left + phase).div_ceil(2).saturating_sub(1);
        }
        if intc & 32 != 0 && self.vif[1].signals_launch() {
            limit = limit.min(tick(held + 1) + IRQ_LATENCY);
        }
        if intc & 16 != 0 && self.vif[0].signals_launch() {
            limit = limit.min(tick(1) + IRQ_LATENCY);
        }
        // The IPU revives a sleeping channel when the other one moves.
        let ipu = [3, 4]
            .iter()
            .any(|&n| self.dmac.armed(n) && self.dmac.can_use_bus(n, &self.iop.sif, &self.ipu));
        // The data for a VIF tells when it interrupts, and any other channel
        // may still replace that. Hence the VIFs come last.
        let mut served = self.dmac.served();
        while let Some(n) = served.checked_ilog2() {
            served ^= 1 << n;
            let n = n as usize;
            if !(self.dmac.can_use_bus(n, &self.iop.sif, &self.ipu) || ipu && matches!(n, 3 | 4)) {
                if self.dmac.drains(n) && self.dmac.armed(8) {
                    // SPR_FROM refills an empty ring at its next grant.
                    // Then the drain can read memory found in a tag.
                    limit = limit.min(tick(2));
                }
                continue;
            }
            if n <= 1 && self.vif[n].stalled() {
                continue;
            }
            let skip = if n == 1 { held } else { 0 };
            if skip != 0 && tick(skip) >= limit {
                continue;
            }
            let scan = if n <= 1 && intc & 16 << n != 0 {
                self.vif[n].scan()
            } else {
                None
            };
            let reach = self.reach(n, (limit + phase).div_ceil(2) - skip, scan);
            if !reach.end {
                limit = limit.min(tick(skip + reach.grants + 1));
            } else if lines & 2 != 0 && self.dmac.signals(n) {
                limit = limit.min(tick(skip + reach.grants) + IRQ_LATENCY);
            }
            // IPU commands finish on an arbitrary quadword.
            let quiet = match n {
                0 | 1 => reach.quiet,
                3 | 4 if intc & 256 != 0 => 0,
                _ => continue,
            };
            let first = quiet.saturating_add(skip + 1).min(limit);
            limit = limit.min(tick(first) + IRQ_LATENCY);
        }
        limit = limit.max(bus);
        if limit > bus {
            self.exact = bus;
            self.unseen = self.lines & !lines;
        } else {
            self.guards.clear();
        }
        limit
    }

    /// The EE has run for some cycles of its window.
    pub(super) fn used_window(&mut self, window: u32, spent: u32) {
        if spent < window {
            self.stretch = BURST_LIMIT;
        } else if window == self.stretch {
            self.stretch = (2 * window).min(STRETCH_LIMIT);
        }
    }

    /// Let the devices run first while the EE is off the bus or halted.
    pub(super) fn hold(&mut self, ticks: u32) -> u32 {
        if !self.busy {
            return ticks;
        }
        let spr = self.dmac.spr_burst();
        self.issued = self.run_bus(ticks, self.phase, &[], |b| spr && !b.dmac.spr_burst());
        self.issued
    }

    /// Run VU0 for up to `limit` cycles. Return those until it stopped.
    pub(super) fn clock_vu0(&mut self, limit: u32) -> u32 {
        let mut used = 0;
        while used < limit && self.vu0.running {
            let (n, result) = self.vu0.run_cached(&mut self.vu0_cache, limit - used);
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.vu[0] += u64::from(n);
            }
            if result.is_err() || self.vu0.debug_halted() {
                self.vu0.running = false;
                self.regs.stat |= 1 << 6;
            }
            used += n;
        }
        used
    }

    /// As hold, for an EE loop that only polls the given pages and
    /// registers. Stop at the grant whose effects it can observe.
    pub(super) fn wait_devices(&mut self, ticks: u32, pages: u64, samples: &[(u32, u32)]) -> u32 {
        if !self.busy {
            return ticks;
        }
        self.issued = self.run_bus(ticks, self.phase, samples, |b| {
            b.raised != [None; 2]
                || b.dma_writes & pages != 0
                || samples.iter().any(|&(p, v)| b.wait_word(p) != Some(v))
        });
        self.issued
    }

    #[inline]
    fn advance_path1(&mut self) {
        if let Some(pos) = self.kick
            && self.gif.ready(1)
        {
            self.kick = if self.gif.push(&mut self.gs, 1, self.vu1.quad(pos)) {
                None
            } else {
                Some(pos.wrapping_add(1))
            }
        }
    }

    /// PATH1 takes one quadword per cycle, up to the end of the packet or a
    /// GS signal. Stop short of data that VU1 has already replaced.
    fn stream_path1(&mut self, limit: u32) -> (u32, bool) {
        let mut n = 0;
        while let Some(pos) = self.kick
            && n < limit
        {
            let left = (limit - n) as usize;
            let mut quads = self.vu1.quads(pos, left, self.lead.left != 0);
            // PATH1 reads before the VU1 store on the same cycle. At
            // the mark the undo log still gives the exact input. Even
            // one cycle later an intervening store could be visible.
            if quads.is_empty()
                && n == 0
                && self.lead.left != 0
                && self.lead.left == self.lead.total
                && let Some(saved) = self.vu1.overwritten_quad(pos)
            {
                quads = std::slice::from_ref(saved);
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.path1_reads[0] += 1;
                }
            }
            if quads.is_empty() {
                break;
            }
            let (count, ended) = self.gif.stream_to_event(&mut self.gs, 1, quads);
            n += count as u32;
            self.kick = (!ended).then(|| pos.wrapping_add(count as u16));
            if ended || self.gs_irq() != self.regs.gs_asserted {
                return (n, true);
            }
        }
        (n, false)
    }

    /// VU1 has not finished yet as far as the board can tell.
    pub(super) fn vu1_running(&self) -> bool {
        self.lead.left != 0 || self.vu1.running
    }

    /// Return VU1 to the board's clock before its memory is used.
    pub(super) fn sync_vu1(&mut self) {
        let left = std::mem::take(&mut self.lead.left);
        if left != 0 {
            let done = self.lead.total - left;
            self.vu1.rewind(&mut self.vu1_cache, done);
        }
    }

    /// As sync_vu1, for a conflict that may well repeat itself.
    fn yield_vu1(&mut self) {
        self.sync_vu1();
        self.lead.limit = (self.lead.limit / 4).max(4);
    }

    /// VIF1 is about to write what remains of a packet.
    pub(super) fn claim_vu1(&mut self, bits: usize) {
        if self.lead.left != 0 {
            let vif = &self.vif[1];
            if vif.conflicts(&self.vu1, vif.span(bits)) {
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.vif_rewinds[0] += 1;
                    self.metrics.vif_rewinds[1] += u64::from(self.lead.total - self.lead.left);
                    self.metrics.vif_rewinds[2] += u64::from(self.lead.left);
                }
                self.lead.upload_conflict();
                self.yield_vu1();
            }
        }
    }

    /// Run VU1 for the next `due` cycles and, while the bus is busy, up to
    /// its next kick. `shared` means that something moves its data at the
    /// same time, so that even the first cycles may have to be repeated.
    fn lead_vu1(&mut self, due: u32, shared: bool) {
        // A quiet bus divides its grants by looking ahead from the current
        // instruction.
        let window = self.lead.window(self.vu1.pc, self.dmac.armed(1));
        let ahead = if self.busy && !self.lockstep() {
            window.min(self.horizon)
        } else {
            0
        };
        let limit = due.max(ahead);
        if shared || limit > due {
            self.vu1.mark();
        }
        let predicted = if (shared || limit > due) && self.predicting() {
            self.take_vu1_prediction(limit)
        } else {
            None
        };
        let (n, event) = if let Some(n) = predicted {
            (n, Ok(()))
        } else {
            self.vu1.run_to_kick(&mut self.vu1_cache, limit)
        };
        if n == 0 {
            self.vu1.unmark();
        }
        (self.lead.left, self.lead.total, self.lead.event) = (n, n, event);
    }

    // PATH1 consumes this cycle's quadword before the running microprogram
    // can replace it. A pending kick holds up nothing except the next one.
    fn step_units(&mut self) -> bool {
        self.advance_path1();
        if self.vu1.running {
            if self.kick.is_none() || !self.vu1.next_is_kick() {
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.vu[1] += 1;
                }
                let done = self.kick.is_none();
                let result = self.vu1.step_cached(&mut self.vu1_cache);
                self.finish_vu1_step(result);
                return done;
            }
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.stalls += 1;
            }
        }
        self.kick.is_none()
    }

    /// Run VU0, VU1 and PATH1 for up to `limit` cycles. Stop early after
    /// one that can release a channel or interrupt the EE, i.e. on which
    /// VU1 stops, or PATH1 completes a packet, signals the GS or forces
    /// the speculative VU1 run to yield.
    fn run_units(&mut self, limit: u32) -> (u32, bool) {
        let mut used = 0;
        let mut event = false;
        while used < limit && !event {
            let mut n = limit - used;
            let running = self.vu1_running();
            let sending = self.kick.is_some() && self.gif.ready(1);
            // The next microinstruction kicks.
            let kicks = running && self.lead.left == 0 && self.vu1.next_is_kick();
            if kicks && self.kick.is_none() || running && sending && self.lockstep() {
                event = self.step_units() && sending;
                n = 1;
                event |= self.gs_irq() != self.regs.gs_asserted;
            } else if !kicks {
                if running && self.lead.left == 0 {
                    self.lead_vu1(n, sending);
                }
                if running {
                    n = n.min(self.lead.left);
                }
                if sending {
                    (n, event) = self.stream_path1(n);
                    if n == 0 {
                        // VIF1 checked only the old lead. Retire the grants
                        // through this cycle before a new lead can load rows
                        // that the grouped transfer still has to write.
                        #[cfg(feature = "ps2-metrics")]
                        {
                            self.metrics.path1_reads[1] += 1;
                            self.metrics.path1_reads[2] +=
                                u64::from(self.lead.total - self.lead.left);
                            self.metrics.path1_reads[3] += u64::from(self.lead.left);
                        }
                        self.yield_vu1();
                        self.step_units();
                        event = true;
                        n = 1;
                    }
                }
                if self.lead.left != 0 {
                    #[cfg(feature = "ps2-metrics")]
                    {
                        self.metrics.vu[1] += u64::from(n);
                    }
                    self.lead.left -= n;
                    if self.lead.left == 0 {
                        self.vu1.unmark();
                        self.lead.retire();
                        self.finish_vu1_step(self.lead.event.map(|()| None));
                    }
                } else if !running && !sending {
                    used = limit;
                    break;
                }
            } else {
                // VU1 stands still until PATH1 has finished its packet.
                if sending {
                    (n, event) = self.stream_path1(n);
                }
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.stalls += u64::from(n);
                }
                if self.kick.is_none() {
                    self.step_units();
                }
            }
            used += n;
            event |= running && !self.vu1_running();
        }
        self.horizon = self.horizon.saturating_sub(used);
        // The two units share no memory, so VU0 can catch up afterwards. A
        // burst of the EE may have taken it further already.
        let ahead = used.min(self.vu0_done);
        self.vu0_done -= ahead;
        self.clock_vu0(used - ahead);
        (used, event)
    }

    // No grant can move anything until VU1 stops or PATH1 completes a
    // packet. VIF0 waits for VU0 in single grants.
    fn bus_idle(&self) -> bool {
        !self.gif.can_drain()
            && !self.launch_due()
            && !(self.dmac.armed(0) && self.vu0.running)
            && self.dmac.channels().all(|n| {
                !self.dmac.can_use_bus(n, &self.iop.sif, &self.ipu)
                    || n <= 1 && self.vif_dma_blocked(n)
                    || n == 2 && self.gif.full()
            })
    }

    // Every channel except `n` sits out until VU1 or PATH1 intervenes.
    fn others_wait(&self, n: usize) -> bool {
        !(self.dmac.armed(0) && self.vu0.running)
            && !self.launch_due()
            && self.dmac.channels().all(|m| {
                m == n
                    || !self.dmac.can_use_bus(m, &self.iop.sif, &self.ipu)
                    || m == 1 && self.vif_dma_blocked(1)
                    || m == 2 && self.gif.full()
            })
    }

    /// Bus grants for which PATH3 stays inside one GIF tag, draining and
    /// refilling its FIFO, while everything else on the bus stands still.
    fn path3_run(&self, limit: u32) -> u32 {
        let (words, image) = self.gif.words(3);
        // A kick issued within a grouped transfer must get the next
        // slice. At a boundary let the ordinary bus grant arbitrate.
        let words = if self.kick.is_some() || self.vu1_running() || self.vif[1].direct() {
            self.gif.path3_limit(words, self.vif[1].direct())
        } else {
            words
        };
        let n = limit.min(words).min(self.dmac.stream_words(2));
        // Register writes can signal the EE from any quadword.
        if n < 2
            || self.gif.queued() == 0
            || !image && self.gs.imr & 0x300 != 0x300
            || !self.others_wait(2)
        {
            0
        } else {
            n
        }
    }

    /// VU0 must be idle and its stop visible before we can write its
    /// memory in a group. Leave DIRECT and packet boundaries to the bus.
    fn vif0_run(&self, limit: u32) -> u32 {
        let n = limit
            .min(self.dmac.stream_words(0))
            .min(self.vif[0].payload_grants());
        if n < 2
            || self.vu0_done != 0
            || self.vif[0].direct()
            || self.vif_blocked(0)
            || self.gif.can_drain()
            || !self.others_wait(0)
        {
            0
        } else {
            n
        }
    }

    /// As path3_run, for a VIF1 packet. VU1 and PATH1 can go on while the
    /// data they use does not overlap with it.
    fn vif1_run(&mut self, limit: u32) -> u32 {
        let mut n = limit
            .min(self.dmac.stream_words(1))
            .min(self.vif[1].payload_grants());
        if n < 2 || self.vif_blocked(1) || self.gif.can_drain() || !self.others_wait(1) {
            return 0;
        }
        if self.vif[1].direct() {
            // Another path could take over where a GIF packet ends.
            if self.kick.is_some() || self.gif.queued() != 0 || self.dmac.armed(2) {
                return 0;
            }
            if self.gs.imr & 0x300 != 0x300 {
                let (words, image) = self.gif.words(2);
                n = n.min(if image { words } else { 0 });
            }
        }
        if self.vu1_running() {
            // A held kick keeps VU1 still up to the end of the packet.
            if self.lead.left == 0 && !(self.kick.is_some() && self.vu1.next_is_kick()) {
                self.lead_vu1(0, true);
                n = n.min(self.lead.left / 2);
            } else if self.lead.left != 0 {
                n = n.min(self.lead.left / 2);
            }
        }
        if n < 2 {
            return 0;
        }
        let (start, len) = self.vif[1].span(128 * n as usize);
        if self.lead.left != 0 && self.vif[1].conflicts(&self.vu1, (start, len)) {
            return 0;
        }
        // PATH1 reads the next quadwords, one per cycle.
        if let Some(pos) = self.kick
            && len != 0
        {
            let gap = start.wrapping_sub(usize::from(pos)) % 1024;
            if gap < 2 * n as usize || gap + len > 1024 {
                return 0;
            }
        }
        n
    }

    /// Advance every device by `ticks` cycles, or up to the end of the bus
    /// grant after which `stop` holds. A polling EE can observe device
    /// changes even when the corresponding interrupt is masked.
    fn run_bus(
        &mut self,
        ticks: u32,
        phase: u32,
        samples: &[(u32, u32)],
        stop: impl Fn(&Self) -> bool,
    ) -> u32 {
        let mut t = 0;
        // An INTC_STAT read sees the VU0 bit on the stop cycle.
        // INTC_MASK gates the interrupt line, not the status latch.
        let mut watch_vu0 = self.regs.mask & 64 != 0;
        let mut coarse = true;
        for &(p, _) in samples {
            match p {
                0x1000f000 => watch_vu0 = true,
                // PATH3 and both VIF channels move these registers with every quadword.
                0x10003020
                | 0x12001000
                | 0x10008010..=0x1000803f
                | 0x10009010..=0x1000903f
                | 0x1000a000..=0x1000a0ff => coarse = false,
                _ => {}
            }
        }
        let mut idle = self.bus_idle();
        while t < ticks {
            let left = ticks - t;
            let watched = self.vu0.running && watch_vu0;
            let bus = if watched { 1 } else { 2 - ((phase + t) & 1) };
            let bulk = left > 2 && bus == 2 && !self.lockstep();
            let mut grants = 0;
            let mut stream = 2;
            let (used, event) = if watched
                && idle
                && self.vu0_done == 0
                && !self.vu1_running()
                && self.kick.is_none()
                && !self.ipu.irq
                && self.gs_irq() == self.regs.gs_asserted
                && !self.lockstep()
            {
                // VU0 is the only unit that can advance. Its return
                // count is exact even if a D/T stop or fault intervenes.
                let n = self.clock_vu0(left);
                self.horizon = self.horizon.saturating_sub(n);
                (n, false)
            } else if bulk && idle {
                self.run_units(left)
            } else {
                if bulk && coarse {
                    grants = self.path3_run(left / 2);
                    if grants == 0 {
                        grants = self.vif1_run(left / 2);
                        stream = 1;
                    }
                    if grants == 0 && self.dmac.armed(0) {
                        grants = self.vif0_run(left / 2);
                        stream = 0;
                    }
                }
                self.run_units(if grants != 0 {
                    2 * grants
                } else {
                    left.min(bus)
                })
            };
            t += used;
            if grants != 0 {
                // An event can admit another channel to its own grant.
                let n = if event { (used - 1) / 2 } else { grants };
                if n != 0 {
                    match stream {
                        0 => self.stream_vif::<0>(n),
                        1 => self.stream_vif::<1>(n),
                        _ => self.stream_path3(n),
                    }
                }
            }
            if event || !idle && grants == 0 {
                if (phase + t) & 1 != 0 {
                    // The event precedes the bus grant.
                    idle = false;
                } else {
                    let drains = self.gif.can_drain();
                    self.gif.drain_one(&mut self.gs);
                    let moved = self.service_vif() | self.service_dma(2) | drains;
                    idle = !moved && self.bus_idle();
                }
            }
            self.settle();
            let new = self.requests() & self.lines;
            if new != 0 {
                self.lines ^= new;
                for (n, at) in self.raised.iter_mut().enumerate() {
                    if new >> n & 1 != 0 {
                        *at = Some(t);
                    }
                }
            }
            if stop(self) {
                break;
            }
        }
        t
    }

    fn settle(&mut self) {
        self.sample_gs_irq();
        if std::mem::take(&mut self.ipu.irq) {
            self.regs.stat |= 1 << 8;
        }
    }

    pub(super) fn advance_devices(&mut self, ticks: u32, hblank: bool, phase: u32) {
        if self.issued != 0 {
            debug_assert_eq!(ticks, self.issued);
            self.issued = 0;
        } else if self.busy || self.active() {
            // A scalar operation may just have started a device.
            self.run_bus(ticks, phase, &[], |_| false);
        } else {
            self.vu0_done = 0;
            self.settle();
        }
        if hblank {
            self.gs.csr |= 4;
            self.sample_gs_irq();
        }
    }

    fn finish_vu1_step(&mut self, result: Result<Option<u16>, u8>) {
        // A predicted halt belongs to its retirement cycle. The same
        // pair can both issue an XGKICK and interrupt the EE.
        if self.vu1.debug_halted() {
            self.regs.stat |= 1 << 7;
        }
        match result {
            Ok(Some(addr)) => {
                #[cfg(feature = "ps2-debug")]
                if super::debug_env("OBELISK_PS2_XGKICK") {
                    let v = &self.vu1;
                    let tag = v.quad(addr);
                    let regs = ((tag >> 60 & 15) as u16).wrapping_sub(1) % 16 + 1;
                    let loops = tag as u16 & 32767;
                    let words = match tag >> 58 & 3 {
                        0 => loops.saturating_mul(regs),
                        1 => loops.saturating_mul(regs).div_ceil(2),
                        _ => loops,
                    };
                    eprintln!(
                        "XGKICK next={:03x} addr={addr:04x} tag={tag:032x} vi={:04x?}",
                        v.pc, v.vi
                    );
                    for i in 1..=words.min(1023) {
                        eprintln!("PATH1 {i:03x} {:032x}", v.quad(addr.wrapping_add(i)));
                    }
                }
                if cfg!(any(test, feature = "ps2-debug")) {
                    self.vif[1].kicks = self.vif[1].kicks.wrapping_add(1);
                }
                self.kick = Some(addr);
            }
            Ok(None) => (),
            Err(_) => {
                if super::debug_env("OBELISK_PS2_VU") {
                    let pc = self.vu1.pc.wrapping_sub(1) as usize & 2047;
                    let pair = &self.vu1.code()[pc * 8..pc * 8 + 8];
                    eprintln!("VU1 error at {pc:#x} pair={pair:02x?}");
                }
                self.vu1.running = false;
                self.regs.stat |= 1 << 7
            }
        }
    }
}

#[test]
fn path1_at_the_mark_reads_the_first_saved_value_without_a_rewind() {
    let mut machine = super::Machine::new(None, 0).unwrap();
    let b = &mut machine.board;
    let label = |n| [n, u32::MAX, 0x62, 0];
    // A+D LABEL, followed by two stores to this very quadword. The
    // first store must not destroy PATH1's input. Nor may the second
    // store replace the original kept for a later rewind.
    assert!(!b.gif.push(&mut b.gs, 1, 14u128 << 64 | 1 << 60 | 0x8001));
    b.kick = Some(0);
    b.vu1.data[..16].copy_from_slice(label(11).map(u32::to_le_bytes).as_flattened());
    b.vu1.vf[1] = label(22);
    b.vu1.vf[2] = label(33);
    let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
    pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
    pairs[0] = 0x000002ff_03e00800u64.to_le_bytes(); // SQ vf1, 0(vi0)
    pairs[1] = 0x000002ff_03e01000u64.to_le_bytes(); // SQ vf2, 0(vi0)
    b.vu1.start(0);
    b.horizon = 8;
    b.busy = true;
    b.lead_vu1(0, true);
    assert_eq!(b.vu1.quad(0) as u32, 33);
    assert_eq!(b.run_units(1), (1, true));
    assert!(b.kick.is_none());
    assert_eq!(b.gs.siglbl >> 32, 11);
    assert_eq!(b.lead.left, 7);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.path1_reads, [1, 0, 0, 0]);
    // A later read must see the store from cycle one, not the value
    // from the mark or the still speculative store from cycle two.
    assert!(!b.gif.push(&mut b.gs, 1, 14u128 << 64 | 1 << 60 | 0x8001));
    b.kick = Some(0);
    assert_eq!(b.run_units(1), (1, true));
    assert_eq!(b.gs.siglbl >> 32, 22);
    assert_eq!(b.vu1.quad(0) as u32, 33);
    assert_eq!(b.lead.left, 0);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.path1_reads, [1, 1, 1, 7]);
}

#[test]
fn a_future_upload_does_not_revoke_a_lead_until_the_conflicting_word() {
    let mut machine = super::Machine::new(None, 0).unwrap();
    let b = &mut machine.board;
    let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
    pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
    pairs[6] = 0x000002ff_01e20041u64.to_le_bytes(); // LQ vf2, 65(vi0)
    b.vu1.start(0);
    b.vif_word(1, 0x6c100040); // V4-32, row 64
    b.horizon = 8;
    b.busy = true;
    b.lead_vu1(0, true);
    assert_eq!(b.lead.left, 8);
    for value in 1..8 {
        b.vif_word(1, value);
        assert_eq!(b.lead.left, 8);
    }
    b.vif_word(1, 8);
    assert_eq!(b.lead.left, 0);
    b.run_units(8);
    assert_eq!(b.vu1.vf[2], [5, 6, 7, 8]);
}

#[test]
fn fill_rows_conflict_only_when_the_data_rows_complete() {
    let mut machine = super::Machine::new(None, 0).unwrap();
    let b = &mut machine.board;
    let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
    pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
    pairs[6] = 0x000002ff_01e20044u64.to_le_bytes(); // LQ vf2, 68(vi0)
    b.vu1.start(0);
    b.vif_word(1, 0x01000502); // two data rows, then three filled rows
    b.vif_word(1, 0x30100000); // STROW
    for value in 1..=4 {
        b.vif_word(1, value);
    }
    b.vif_word(1, 0x6c100040);
    b.horizon = 8;
    b.busy = true;
    b.lead_vu1(0, true);
    for _ in 0..7 {
        b.vif_word(1, 0);
        assert_eq!(b.lead.left, 8);
    }
    b.run_units(2);
    b.vif_word(1, 0);
    assert_eq!(b.lead.left, 0);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.vif_rewinds, [1, 2, 6]);
    b.run_units(6);
    assert_eq!(b.vu1.vf[2], [1, 2, 3, 4]);
}

#[test]
fn strided_upload_skips_gaps_even_across_the_end_of_vu_memory() {
    for (address, remaining) in [(1023, 0), (0, 8), (1, 8), (2, 0), (3, 8)] {
        let mut machine = super::Machine::new(None, 0).unwrap();
        let b = &mut machine.board;
        let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
        pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
        pairs[6] = (0x000002ff_01e20000u64 | address).to_le_bytes();
        b.vu1.start(0);
        b.vif_word(1, 0x01000103); // one data row, two skipped rows
        b.vif_word(1, 0x6f1003ff); // two V4-5 rows per word
        b.horizon = 8;
        b.busy = true;
        b.lead_vu1(0, true);
        b.vif_word(1, u32::MAX);
        assert_eq!(b.lead.left, remaining, "row {address}");
        b.run_units(8);
        let expected = if remaining == 0 {
            [248, 248, 248, 128]
        } else {
            [0; 4]
        };
        assert_eq!(b.vu1.vf[2], expected);
    }
}

#[test]
fn a_vif_conflict_shortens_only_the_matching_dma_window() {
    let mut lead = Lead::default();
    assert_eq!(lead.window(7, true), LEAD_LIMIT);
    lead.total = 1024;
    lead.left = 724; // 300 useful cycles, round up to 512
    lead.upload_conflict();
    assert_eq!(lead.window(7, false), LEAD_LIMIT);
    assert_eq!(lead.window(8, true), LEAD_LIMIT);
    assert_eq!(lead.window(7 + 2048, true), 512);
    lead.left = 0;
    lead.total = 12;
    lead.retire();
    assert_eq!(lead.window(7, true), 512);
    lead.total = 512;
    lead.retire();
    assert_eq!(lead.window(7, true), 544);
}

#[test]
fn an_early_upload_keeps_a_useful_window_and_recovers_to_the_limit() {
    let mut lead = Lead::default();
    lead.window(5, true);
    lead.total = LEAD_LIMIT;
    lead.left = LEAD_LIMIT - 2;
    lead.upload_conflict();
    assert_eq!(lead.window(5, true), 256);
    lead.left = 0;
    for expected in (256..LEAD_LIMIT).step_by(32) {
        assert_eq!(lead.window(5, true), expected);
        lead.total = expected;
        lead.retire();
    }
    assert_eq!(lead.window(5, true), LEAD_LIMIT);
    lead.total = LEAD_LIMIT;
    lead.retire();
    assert_eq!(lead.window(5, true), LEAD_LIMIT);
}

#[test]
fn fbrst_interrupts_on_retirement_and_never_on_a_prediction() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let code = [
        0x2ff_8000033cu64,
        0x080002ff_10010007,
        0x400002ff_10010001,
        0x2ff_8000033c,
    ];
    let words = code.map(u64::to_le_bytes);
    b.vu1.code_mut()[..32].copy_from_slice(words.as_flattened());
    b.vu0.code_mut()[..32].copy_from_slice(words.as_flattened());
    b.vu0.set_control(28, 8);
    b.vu1.set_control(28, 8);
    b.vu0.start(0);
    b.vu1.start(0);
    b.lead_vu1(8, true);
    assert_eq!(b.regs.stat & 0xc0, 0);
    assert_eq!(b.lead.left, 2);
    assert_eq!(b.run_units(1), (1, false));
    assert_eq!(b.regs.stat & 0xc0, 0);
    assert_eq!(b.run_units(7), (1, true));
    assert_eq!(b.regs.stat & 0xc0, 0xc0);
    assert_eq!((b.vu0.vi[1], b.vu1.vi[1]), (7, 7));
    b.regs.stat &= !0xc0;
    b.run_units(4);
    assert_eq!(b.regs.stat & 0xc0, 0);
}

#[test]
fn fbrst_changes_cancel_a_predicted_debug_stop_before_it_retires() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // T on the second pair, followed by E and its delay pair.
    let code = [
        0x2ff_8000033cu64,
        0x080002ff_10010007,
        0x400002ff_10010001,
        0x2ff_8000033c,
    ];
    b.vu1.code_mut()[..32].copy_from_slice(code.map(u64::to_le_bytes).as_flattened());
    b.write_vu1_fbrst(8);
    b.start_vu1(0);
    b.lead_vu1(8, true);
    assert!(b.vu1.debug_halted());
    assert_eq!(b.vu1_control(29), 1);
    assert_eq!(b.run_units(1), (1, false));
    b.write_vu1_fbrst(0);
    assert_eq!((b.vu1.pc, b.vu1.vi[1]), (1, 0));
    assert_eq!(b.run_units(6), (3, true));
    assert_eq!((b.vu1_control(29), b.vu1.vi[1]), (0, 1));
    assert_eq!(b.regs.stat & 0x80, 0);
}

#[test]
fn vu0_wait_retires_at_the_stop_with_or_without_other_bus_users() {
    for mode in 0..5 {
        for masked in [false, true] {
            let mut m = super::Machine::new(None, 0).unwrap();
            let b = &mut m.board;
            b.regs.mask = if masked { 0 } else { 64 };
            b.lines = 3;
            b.horizon = 45;
            b.busy = true;
            let pairs = b.vu0.code_mut().as_chunks_mut::<8>().0;
            pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
            pairs[10][..4].copy_from_slice(&0x7e000000u32.to_le_bytes());
            b.vu0.start(0);
            match mode {
                1 => {
                    b.vu1
                        .code_mut()
                        .as_chunks_mut::<8>()
                        .0
                        .fill(0x000002ff_8000033cu64.to_le_bytes());
                    b.vu1.start(0);
                }
                2 => {
                    // One A+D word from a pending kick, consumed before the fault.
                    assert!(!b.gif.push(&mut b.gs, 1, 14u128 << 64 | 1 << 60 | 0x8001));
                    b.kick = Some(0);
                    b.vu1.data[..16].copy_from_slice(
                        &(0x62u128 << 64 | 0xffffffffu128 << 32 | 47).to_le_bytes(),
                    );
                }
                3 => {
                    b.dmac.reg(0xe000, Some(1));
                    b.dmac.reg(0x8020, Some(4));
                    b.dmac.reg(0x8000, Some(0x101));
                }
                4 => {
                    // EE macro instructions have already consumed the first three clocks.
                    b.vu0_done = b.clock_vu0(3);
                }
                _ => {}
            }
            let status = [(0x1000f000, b.regs.stat)];
            let ticks = b.wait_devices(45, 0, if masked { &status } else { &[] });
            assert_eq!(ticks, 11, "mode {mode} masked {masked}");
            assert_eq!(b.horizon, 34);
            assert_eq!(b.regs.stat & 64, 64);
            assert_eq!(b.raised[0], (!masked).then_some(11));
            if mode == 1 {
                b.sync_vu1();
                assert_eq!(b.vu1.pc, 11);
            }
            if mode == 2 {
                assert_eq!(b.gs.siglbl >> 32, 47);
                assert_eq!(b.kick, None);
            }
            if mode == 3 {
                assert!(!b.dmac.armed(0));
            }
        }
    }
}
