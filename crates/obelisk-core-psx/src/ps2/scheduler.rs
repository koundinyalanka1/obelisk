use super::{Board, DiscRequest, DmaStream, EE_HZ, Halt, Machine, iop_bus::IopBus};
use cpu_r5900::Step;

/// EE cycles before a newly raised INTC or DMAC request reaches the core.
/// The controllers answer across the bus, so a loop already polling
/// INTC_STAT reads a new bit before the kernel handler acknowledges it.
/// sceGsSyncV waits for VBON that way while games keep the interrupt
/// enabled for their own handlers. The handler must still run before the
/// wait's closing DI, half a dozen instructions after the loop exits.
pub(super) const IRQ_LATENCY: u32 = 8;

impl Machine {
    pub fn begin_field(&mut self) -> u64 {
        let pal = self.board.regs.pal;
        // Keep one time base across SetGsCrt changes, including mid-session.
        let num = EE_HZ * if pal { 1200 } else { 1001 };
        let den = 60000;
        let total = num + self.fraction;
        self.fraction = total % den;
        // Fields begin at VBLANK IN. The falling edge comes after the
        // non-visible lines, leaving the processors time to service IN
        // before OUT. Latch the mode even if SetGsCrt runs mid-field.
        let (blank, lines) = if pal { (49, 625) } else { (45, 525) };
        self.board.regs.blank_ticks = (total / den * blank / lines) as u32;
        total / den
    }
    pub fn run_budget(&mut self, left: &mut u64) -> Option<DiscRequest> {
        // ps2-debug: IOP breakpoints. Listed addresses switch the
        // IOP to single steps, which changes its timing.
        let bps: Vec<u32> = if cfg!(feature = "ps2-debug") {
            std::env::var("OBELISK_PS2_IOPBP")
                .map(|v| {
                    v.split(',')
                        .filter_map(|x| u32::from_str_radix(x.trim_start_matches("0x"), 16).ok())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let b = &mut self.board;
        #[cfg(feature = "ps2-debug")]
        let trace_iop_irq = super::debug_env("OBELISK_PS2_IOP_IRQ");
        #[cfg(feature = "ps2-debug")]
        let mut watches: Vec<_> = std::env::var("OBELISK_PS2_WATCH")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            .map(|a| a & !15)
            .filter(|&a| a < b.ram.as_slice().len())
            .map(|a| {
                (
                    a,
                    <[u8; 16]>::try_from(&b.ram.as_slice()[a..a + 16]).unwrap(),
                )
            })
            .collect();
        let mut wait = cpu_r5900::WaitLoop::default();
        b.dma_writes = 0;
        // Plain EE execution cannot observe a timer between edges.
        // Accumulate short DMA grants until the first observable tick.
        let mut timer_ticks = 0;
        let mut timer_limit = b.timer_deadline();
        // The line deadline is invariant across short grants. Keep the
        // fractional beam position for mid-line resets and CDVD yields.
        let rate = |pal| if pal { 15625 * 1001 } else { 15750000 };
        let mut beam_rate = rate(b.regs.pal);
        let mut hblank_in = (EE_HZ * 1001 - self.beam).div_ceil(beam_rate);
        while *left > 0 {
            let mut budget = b.grant_deadline(
                ((*left).min(hblank_in).min(1024) as u32).min(timer_limit),
                self.credit,
                bps.is_empty().then_some(&self.iop_cpu),
                wait.active(),
            );
            #[cfg(feature = "ps2-debug")]
            let watch_pc = self.cpu.pc;
            #[cfg(feature = "ps2-debug")]
            if !watches.is_empty() {
                budget = 1;
            }
            // Lines fall at once but rise IRQ_LATENCY cycles after the
            // request, so an acknowledged request never reaches the core.
            let request = u32::from(b.regs.stat & b.regs.mask != 0) | u32::from(b.dmac.irq()) << 1;
            let seen = self.cpu.cop0.regs[13] >> 10 & 3;
            let line = if request & !seen == 0 || b.regs.irq_wait >= IRQ_LATENCY {
                b.regs.irq_wait = 0;
                request
            } else {
                budget = budget.min(IRQ_LATENCY - b.regs.irq_wait);
                request & seen
            };
            self.cpu.irq(line & 1 != 0, line & 2 != 0);
            #[cfg(feature = "ps2-metrics")]
            {
                b.metrics.grants[match budget {
                    0..=2 => 0,
                    3..=8 => 1,
                    9..=32 => 2,
                    _ => 3,
                }] += 1;
            }
            let mut spent = budget;
            if b.dmac.spr_burst() {
                // Fetches use the bus in this cacheless interpreter.
                self.cpu.cop0.tick(budget);
            } else if self.halt.is_none() && !b.regs.exit {
                if b.rom.is_none() && b.dispatch(&mut self.cpu, &mut self.interrupted) {
                    spent = 1;
                } else if b.regs.waiting == 0 || self.interrupted.is_some() {
                    // Only ROM boots have an uninterrupted EE register file
                    // outside scalar dispatch. No hint crosses run_budget.
                    if b.dma_writes != 0 {
                        wait.sync(&mut self.cpu);
                        wait.invalidate_pages(std::mem::take(&mut b.dma_writes));
                    }
                    spent = if b.rom.is_some() {
                        let n = wait.advance(&mut self.cpu, b, budget);
                        #[cfg(feature = "ps2-debug")]
                        if !watches.is_empty() || trace_iop_irq || self.profile.is_some() {
                            wait.sync(&mut self.cpu);
                        }
                        n
                    } else {
                        0
                    };
                    #[cfg(feature = "ps2-metrics")]
                    {
                        b.metrics.probes += std::mem::take(&mut wait.probes);
                        b.metrics.wait_ticks += u64::from(spent);
                        b.metrics.hits += u64::from(spent != 0);
                    }
                    if spent == 0 {
                        // A changed poll or CP0 interrupt invalidates the wait.
                        // Do not extend ordinary execution using its horizon.
                        if b.wait_bus != 0 {
                            budget = budget.min(b.wait_bus);
                        } else if b.local_vu > 128 {
                            budget = budget.min(16);
                        }
                        #[cfg(feature = "ps2-debug")]
                        {
                            spent = if let Some(p) = &mut self.profile {
                                self.cpu.run_observed(b, budget, |a, w| p.visit(a, w))
                            } else {
                                self.cpu.run_plain_until_scalar(b, budget)
                            };
                        }
                        #[cfg(not(feature = "ps2-debug"))]
                        {
                            spent = self.cpu.run_plain_until_scalar(b, budget);
                        }
                    }
                    self.skipped = self.skipped.wrapping_add(spent as u64);
                    // Commit a plain burst before the following MMIO write.
                    // Newly armed DMA must not inherit cycles prior to STR.
                    if spent == 0 {
                        wait.clear();
                        #[cfg(feature = "ps2-metrics")]
                        {
                            b.metrics.scalar += 1;
                        }
                        // Scalar instructions can read or reprogram the timers.
                        if timer_ticks != 0 {
                            b.advance_timers(timer_ticks, false);
                            timer_ticks = 0;
                        }
                        timer_limit = 1;
                        let pc = self.cpu.pc;
                        let regs_before = [3usize, 4, 5, 6].map(|r| self.cpu.gpr[r] as u32);
                        if !Board::return_from_handler(&mut self.cpu, &mut self.interrupted)
                            && let Step::Exception(code) = self.cpu.step(b)
                        {
                            #[cfg(feature = "ps2-metrics")]
                            {
                                b.metrics.exceptions += 1;
                            }
                            #[cfg(feature = "ps2-debug")]
                            if !matches!(code, 0 | 8) && super::debug_env("OBELISK_PS2_EXCEPTION") {
                                let cp0 = &self.cpu.cop0.regs;
                                eprintln!(
                                    "EE exception {code} pc={pc:#010x} epc={:#010x} badvaddr={:#010x} cause={:#010x} t={} gpr={:08x?}",
                                    cp0[14],
                                    cp0[8],
                                    cp0[13],
                                    self.ticks,
                                    self.cpu.gpr.map(|r| r as u32)
                                );
                            }
                            // ps2-debug: EE kernel calls with their arguments.
                            if code == 8 && super::debug_env("OBELISK_PS2_SYSCALL") {
                                eprintln!(
                                    "syscall {:#x} a0={:#x} a1={:#x} a2={:#x} pc={pc:#010x} t={}",
                                    regs_before[0] as i32,
                                    regs_before[1],
                                    regs_before[2],
                                    regs_before[3],
                                    self.ticks
                                );
                            }
                            if b.rom.is_none() {
                                self.halt = Some(Halt::Exception { pc, code });
                            }
                        }
                        spent += 1;
                    }
                }
            }
            if line != request {
                b.regs.irq_wait += spent;
            }
            *left -= spent as u64;
            #[cfg(feature = "ps2-debug")]
            if let Some(p) = &mut self.profile {
                p.record(b, budget, spent);
                if b.vu1.running {
                    p.sample_vu(b);
                }
            }
            self.ticks = self.ticks.wrapping_add(spent as u64);
            self.beam += spent as u64 * beam_rate;
            hblank_in -= u64::from(spent);
            let hblank = hblank_in == 0;
            if hblank {
                self.beam -= EE_HZ * 1001;
            }
            // A mode write takes effect on the following grant.
            if hblank || beam_rate != rate(b.regs.pal) {
                beam_rate = rate(b.regs.pal);
                hblank_in = (EE_HZ * 1001 - self.beam).div_ceil(beam_rate);
            }
            timer_ticks += spent;
            timer_limit -= spent;
            if timer_limit == 0 || hblank {
                b.advance_timers(timer_ticks, hblank);
                timer_ticks = 0;
                timer_limit = b.timer_deadline();
            }
            b.advance_devices(spent, hblank, self.credit & 1);
            #[cfg(feature = "ps2-debug")]
            for (a, previous) in &mut watches {
                let data = &b.ram.as_slice()[*a..*a + 16];
                if data != previous.as_slice() {
                    eprintln!(
                        "EE RAM {a:#010x} pc={watch_pc:#010x} ra={:#010x} t={} data={:032x}",
                        self.cpu.gpr[31] as u32,
                        self.ticks,
                        u128::from_le_bytes(data.try_into().unwrap())
                    );
                    previous.copy_from_slice(data);
                }
            }
            self.credit += spent;
            let ticks = self.credit / 8;
            self.credit %= 8;
            if b.iop.sif.reset {
                b.iop.sif.reset = false;
                self.iop_cpu = cpu_r3000a::Cpu::power_on_iop();
            }
            if ticks != 0 || hblank {
                #[cfg(feature = "ps2-debug")]
                let previous = b.iop.interrupts.status();
                if let Some(rom) = &b.rom {
                    let mut bus = IopBus(&mut b.iop, rom);
                    let mut left = ticks;
                    while left != 0 {
                        self.iop_cpu.set_external_irq(bus.0.irq());
                        if !bps.is_empty() {
                            let pc = self.iop_cpu.pc();
                            if bps.contains(&pc) {
                                let r = |i| self.iop_cpu.reg(i);
                                eprintln!(
                                    "IOPBP {pc:#x} v0={:#x} a0={:#x} a1={:#x} a2={:#x} a3={:#x} ra={:#x} s0={:#x} s1={:#x}",
                                    r(2),
                                    r(4),
                                    r(5),
                                    r(6),
                                    r(7),
                                    r(31),
                                    r(16),
                                    r(17)
                                );
                            }
                            self.iop_cpu.step(&mut bus);
                            left -= 1;
                            continue;
                        }
                        #[cfg(feature = "ps2-metrics")]
                        {
                            b.metrics.iop_bursts += 1;
                        }
                        left -= self.iop_cpu.run_iop(&mut bus, left);
                        if left > 0 {
                            if cfg!(feature = "ps2-debug") {
                                super::iop_bus::DEBUG_IOP_PC
                                    .store(self.iop_cpu.pc(), std::sync::atomic::Ordering::Relaxed);
                            }
                            self.iop_cpu.step(&mut bus);
                            // ps2-debug: the IOP caller of each traced CDVD command.
                            if cfg!(feature = "ps2-debug")
                                && super::iop_bus::DEBUG_NCMD
                                    .swap(false, std::sync::atomic::Ordering::Relaxed)
                            {
                                let r = |i| self.iop_cpu.reg(i);
                                eprintln!(
                                    "NCMD at IOP pc={:#x} ra={:#x} sp={:#x} a0={:#x} a1={:#x} a2={:#x} a3={:#x} v0={:#x} v1={:#x} s0={:#x} s1={:#x} s2={:#x} s3={:#x} s4={:#x} s5={:#x} s6={:#x} s7={:#x} t0={:#x} t1={:#x}",
                                    super::iop_bus::DEBUG_IOP_PC
                                        .load(std::sync::atomic::Ordering::Relaxed),
                                    r(31),
                                    r(29),
                                    r(4),
                                    r(5),
                                    r(6),
                                    r(7),
                                    r(2),
                                    r(3),
                                    r(16),
                                    r(17),
                                    r(18),
                                    r(19),
                                    r(20),
                                    r(21),
                                    r(22),
                                    r(23),
                                    r(8),
                                    r(9)
                                );
                                let sp = r(29) as usize & 0x1fffff;
                                let ram = bus.0.ram.as_slice();
                                let words: Vec<String> = (0..160)
                                    .map(|i| {
                                        let a = (sp + 4 * i) & 0x1ffffc;
                                        format!(
                                            "{:x}:{:x}",
                                            a,
                                            u32::from_le_bytes(ram[a..a + 4].try_into().unwrap())
                                        )
                                    })
                                    .collect();
                                eprintln!("NCMD stack {}", words.join(" "));
                            }
                            left -= 1
                        }
                    }
                }
                #[cfg(feature = "ps2-metrics")]
                if !hblank && ticks < b.iop.clock_limit {
                    b.metrics.deferred += u64::from(ticks);
                }
                b.iop.advance(ticks, hblank);
                #[cfg(feature = "ps2-debug")]
                if trace_iop_irq && previous != b.iop.interrupts.status() {
                    eprintln!(
                        "IOP IRQ t={} pc={:#010x} status={previous:#010x}->{:#010x} grant={ticks} ee={:#010x}",
                        self.ticks / 8,
                        self.iop_cpu.pc(),
                        b.iop.interrupts.status(),
                        self.cpu.pc,
                    );
                }
            }
            if b.regs.blank_ticks != 0 {
                b.regs.blank_ticks -= spent;
                if b.regs.blank_ticks == 0 {
                    b.end_blank();
                }
            }
            if ticks != 0
                && let Some(request) = b.iop.drive(|cd| cd.advance(ticks))
            {
                if timer_ticks != 0 {
                    b.advance_timers(timer_ticks, false);
                }
                wait.sync(&mut self.cpu);
                b.iop.sync_clocks();
                return Some(request);
            }
        }
        if timer_ticks != 0 {
            b.advance_timers(timer_ticks, false);
        }
        wait.sync(&mut self.cpu);
        b.iop.sync_clocks();
        b.gs.csr ^= 1 << 13;
        b.gs.csr |= 8;
        b.sample_gs_irq();
        b.regs.stat |= 4;
        b.iop.interrupts.latch(1 | b.iop.timers.vblank(true) as u32);
        None
    }
}
impl Board {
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
    fn end_blank(&mut self) {
        self.iop.sync_clocks();
        self.iop
            .interrupts
            .latch(1 << 11 | self.iop.timers.vblank(false) as u32);
        self.regs.stat |= 1 << 3;
    }
    // Only a verified read-only period can cross an IOP tick.
    // A scalar operation, timer/SIF edge or reset cancels the extension.
    fn local_window(&mut self, limit: u32, credit: u32, iop: Option<&cpu_r3000a::Cpu>) -> u32 {
        let narrow = 8 - credit;
        let wide = limit.min(
            self.iop
                .clock_limit
                .saturating_mul(8)
                .saturating_sub(credit + 1),
        );
        if wide > narrow
            && !self.iop.sif.reset
            && self.iop.can_defer((wide + credit) / 8)
            && let (Some(cpu), Some(rom)) = (iop, &self.rom)
            && {
                let bus = IopBus(&mut self.iop, rom);
                cpu.idle_jump(&bus) || cpu.iop_wait_period(&bus).is_some()
            }
        {
            wide
        } else {
            narrow.min(limit)
        }
    }

    // During a PATH3 transfer, the FIFO can keep its occupancy
    // through consecutive bus grants. A pending XGKICK cannot take
    // PATH1 here. Stop before a running VU can end or issue another kick.
    fn path3_grant(
        &mut self,
        bus: u32,
        mut limit: u32,
        credit: u32,
        iop: Option<&cpu_r3000a::Cpu>,
    ) -> u32 {
        if limit <= bus
            || self.gif.path3_words(4) != 4
            || self.vu0.running
            || self.ipu.irq
            || self.iop.sif.reset
        {
            return bus;
        }
        let Some((src, count)) = self.dmac.path3_source(&self.iop.sif, self.vif_blocked(1)) else {
            return bus;
        };
        if !self.vu1.running && self.kick.is_none() {
            let words = self.gif.path3_words(count.min(256));
            limit = self.local_window(limit.min(2 * words - (credit & 1)), credit, iop);
        } else {
            limit = limit.min(8 - credit);
        }
        if self.vu1.running && (self.kick.is_none() || !self.vu1.next_is_kick()) {
            limit = self.vu1.local_cycles(&self.vu1_cache, limit);
        }
        if limit > bus {
            self.stream = Some(DmaStream::Path3(src));
            self.stream_bytes = 16 * ((limit + (credit & 1)) / 2).max(4);
        }
        bus.max(limit)
    }

    #[cfg(test)]
    fn device_deadline(&mut self, limit: u32, credit: u32, cpu: Option<&cpu_r3000a::Cpu>) -> u32 {
        self.grant_deadline(limit, credit, cpu, false)
    }

    /// Upper bound on the next observable event in EE ticks. The IOP
    /// fractional clock also contains the half-rate DMA bus phase.
    fn grant_deadline(
        &mut self,
        mut limit: u32,
        credit: u32,
        iop_cpu: Option<&cpu_r3000a::Cpu>,
        ee_wait: bool,
    ) -> u32 {
        self.stream = None;
        self.local_vu = 0;
        self.wait_bus = 0;
        self.issued_vu = 0;
        // A left/right transfer used to end the current grant. Preserve
        // the IOP CPU/DMA ordering when grouping it with local EE work.
        self.iop_window = 8 - credit;
        if self.regs.blank_ticks != 0 {
            limit = limit.min(self.regs.blank_ticks);
        }
        let bus = 2 - (credit & 1);
        if self.gif.can_drain() {
            limit = limit.min(self.path3_grant(bus, limit, credit, iop_cpu));
        } else if self.dmac.spr_burst()
            && !self.vu0.running
            && !self.vu1.running
            && self.kick.is_none()
            && !self.ipu.irq
        {
            // No EE instruction can observe an intermediate write. Preserve
            // the DMA bus phase, including after a one-tick timer cut.
            let words = self.dmac.spr_words();
            let span = if words > 1 {
                self.local_window(limit.min(2 * words - (credit & 1)), credit, iop_cpu)
            } else {
                bus
            };
            limit = limit.min(span.max(bus));
        } else if self.dmac.active(&self.iop.sif, &self.ipu) {
            // Combine VIF1 grants only while no other device can
            // release a wait or observe intermediate results.
            let until_iop = (8 - credit).min(limit);
            let vif_alone = limit > bus
                && !self.vu0.running
                && !self.ipu.irq
                && !self.iop.sif.reset
                && self.dmac.only_vif1(&self.iop.sif, &self.gif);
            // A packet with stable ownership can keep VIF1 blocked.
            // A running VU must also stay local for the whole grant.
            let streaming = vif_alone
                && self.kick.is_some()
                && until_iop > bus
                && self.gif.path1_local(until_iop);
            let grant = if streaming && self.vif_blocked(1) {
                if self.vu1.running {
                    self.vu1.local_cycles(&self.vu1_cache, until_iop)
                } else {
                    until_iop
                }
            } else if vif_alone
                && self.kick.is_none()
                && self.vu1.running
                && self.vif[1].waiting(true, &self.gif)
            {
                // Bound lookahead by the actual IOP and timer horizon.
                let ceiling = if ee_wait { limit } else { limit.min(128) };
                let window = self.local_window(ceiling, credit, iop_cpu);
                if ee_wait {
                    self.wait_bus = bus;
                    window.max(until_iop)
                } else {
                    self.local_vu = self
                        .vu1
                        .local_cycles(&self.vu1_cache, window.max(until_iop));
                    self.local_vu
                }
            } else if vif_alone
                && (self.kick.is_none() || streaming)
                && (!self.vu1.running || self.kick.is_none())
                && until_iop > bus
                && let Some((src, count)) = self.dmac.vif_source(limit.div_ceil(2).clamp(4, 256))
            {
                // Stay inside one packet. PATH1 overlap requires the original
                // interleaving, even when the IOP is idle.
                let grants = self.vif_grants(src, count);
                if grants >= 2 {
                    let span = limit.min(grants * 2 - (credit & 1));
                    let window = if self.kick.is_none() {
                        self.local_window(span, credit, iop_cpu)
                    } else {
                        until_iop.min(span)
                    };
                    let window = if self.vu1.running {
                        let words = (window + (credit & 1)) / 2;
                        self.vif[1].unpack_range(words).map_or(0, |(start, len)| {
                            self.vu1.unpack_cycles(&self.vu1_cache, window, start, len)
                        })
                    } else {
                        window
                    };
                    if window > bus {
                        self.stream = Some(DmaStream::Vif1(src));
                        self.stream_bytes = 16 * ((window + (credit & 1)) / 2).max(4);
                    }
                    window
                } else {
                    bus
                }
            } else {
                bus
            };
            limit = limit.min(bus.max(grant));
        } else if ee_wait
            && self.vu1.running
            && !self.vu0.running
            && self.kick.is_none()
            && !self.ipu.irq
            && limit > 16
        {
            let horizon = self.local_window(limit, credit, iop_cpu);
            if horizon > 16 {
                self.local_vu = self.vu1.local_cycles(&self.vu1_cache, horizon);
            }
        }
        if self.vu0.running || self.vu1.running || self.kick.is_some() {
            // Only a verified local wait can exceed the normal VU slice.
            if self.wait_bus == 0 {
                limit = limit.min(self.local_vu.max(16));
            }
        }
        if let Some(n) = self.iop.cdvd.ticks_to_read() {
            limit = limit.min(n.saturating_mul(8).saturating_sub(credit).max(1));
        }
        // Group only consecutive local operations before the next IOP
        // tick. Extending arbitrary code across that edge can shift the
        // IOP interrupt phase even if a J/NOP loop was idle at entry.
        self.group_local = limit > self.iop_window
            && self.stream.is_none()
            && !self.vu0.running
            && !self.vu1.running
            && self.kick.is_none()
            && !self.iop.sif.reset
            && !self.dmac.spr_burst();
        limit
    }

    fn timer_deadline(&self) -> u32 {
        let mut limit = u32::MAX;
        for t in &self.regs.timers {
            if t[1] & 128 == 0 || t[1] & 3 == 3 {
                continue;
            }
            let shift = 1 + (t[1] & 3) * 4;
            let until = if t[0] < t[2] {
                t[2] - t[0]
            } else {
                65536 - t[0]
            };
            // An older snapshot can carry more divider ticks than the
            // current clock permits. Apply that residue on the first tick.
            if t[4] >= 1 << shift {
                return 1;
            }
            limit = limit.min((until << shift) - t[4]);
        }
        limit
    }
    // Direct board tests step all devices together.
    #[cfg(test)]
    fn deadline(&mut self, limit: u32, credit: u32) -> u32 {
        self.device_deadline(limit.min(self.timer_deadline()), credit, None)
    }
    #[cfg(test)]
    fn advance(&mut self, ticks: u32, hblank: bool, dma_phase: u32) {
        self.advance_timers(ticks, hblank);
        self.advance_devices(ticks, hblank, dma_phase);
    }
    fn advance_timers(&mut self, ticks: u32, hblank: bool) {
        for (n, t) in self.regs.timers.iter_mut().enumerate() {
            if t[1] & 128 == 0 {
                continue;
            }
            let add = if t[1] & 3 == 3 {
                t[4] = 0;
                u32::from(hblank)
            } else {
                // Bus clock, /16, /256 in half-rate EE cycles.
                let shift = 1 + (t[1] & 3) * 4;
                let elapsed = t[4].wrapping_add(ticks);
                t[4] = elapsed & ((1 << shift) - 1);
                elapsed >> shift
            };
            let value = t[0].wrapping_add(add);
            if t[0] < t[2] && value >= t[2] {
                if t[1] & 0x500 == 0x100 {
                    self.regs.stat |= 1 << (9 + n);
                    t[1] |= 1024
                }
                if t[1] & 64 != 0 {
                    t[0] = value % t[2];
                    continue;
                }
            }
            if value >= 65536 && t[1] & 0xa00 == 0x200 {
                self.regs.stat |= 1 << (9 + n);
                t[1] |= 2048
            }
            t[0] = value & 65535;
        }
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
    fn advance_devices(&mut self, ticks: u32, hblank: bool, dma_phase: u32) {
        if hblank {
            self.gs.csr |= 4
        }
        if self.issued_vu != 0 {
            // wait_grant issued exactly this prefix. Every DMA channel
            // remained blocked and PATH1 was idle for its duration.
            debug_assert_eq!(ticks, self.issued_vu);
            self.issued_vu = 0;
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.wait_vu_cycles += u64::from(ticks);
                self.metrics.vu[1] += u64::from(ticks);
            }
            self.sample_gs_irq();
            return;
        }
        // A single scalar instruction can reprogram VIF, DMA or VU memory.
        // Only a multi-cycle plain burst preserves the verified grant.
        if ticks > 1 && self.kick.is_some() && matches!(self.stream, Some(DmaStream::Vif1(_))) {
            self.stream = None;
            // VIF writes can overlap the following GIF source. Consume
            // one PATH1 quadword each EE cycle, then the half-rate DMA.
            for i in 0..ticks {
                self.advance_path1();
                if (i + dma_phase) & 1 != 0 {
                    self.stream_vif(1);
                }
            }
            self.sample_gs_irq();
            return;
        }
        let mut left = ticks;
        while left != 0 {
            if !self.vu0.running && !self.vu1.running && self.kick.is_none() {
                break;
            }
            if left > 1 && self.vu0.running && !self.vu1.running && self.kick.is_none() {
                let (used, event) = self.vu0.run_cached(&mut self.vu0_cache, left);
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.vu[0] += u64::from(used);
                }
                if event.is_err() {
                    self.vu0.running = false;
                    self.regs.stat |= 1 << 6;
                }
                left -= used;
                continue;
            }
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.vu[0] += u64::from(self.vu0.running);
                self.metrics.stalls +=
                    u64::from(self.vu1.running && self.kick.is_some() && self.vu1.next_is_kick());
            }
            if self.vu0.running && self.vu0.step_cached(&mut self.vu0_cache).is_err() {
                self.vu0.running = false;
                self.regs.stat |= 1 << 6
            }
            self.advance_path1();
            if self.vu1.running && (self.kick.is_none() || !self.vu1.next_is_kick()) {
                // PATH1 has consumed this cycle's word. Once idle, it
                // cannot observe another vector write until the next kick.
                if left > 1 && self.kick.is_none() && !self.vu0.running {
                    let (used, event) = self.vu1.run_cached(&mut self.vu1_cache, left);
                    #[cfg(feature = "ps2-metrics")]
                    {
                        self.metrics.vu[1] += u64::from(used);
                    }
                    self.finish_vu1_step(event);
                    if used == left
                        && ticks <= self.local_vu
                        && self.vu1.running
                        && event == Ok(None)
                    {
                        self.sample_gs_irq();
                        return;
                    }
                    left -= used;
                    continue;
                }
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.vu[1] += 1;
                }
                let event = self.vu1.step_cached(&mut self.vu1_cache);
                self.finish_vu1_step(event);
            }
            left -= 1;
        }
        let dma_ticks = (ticks + dma_phase) & !1;
        match self.stream.take() {
            Some(DmaStream::Path3(_)) if dma_ticks >= 4 => self.stream_path3(dma_ticks / 2),
            Some(DmaStream::Vif1(_)) if dma_ticks >= 4 => {
                #[cfg(feature = "ps2-metrics")]
                if self.vu1.running {
                    self.metrics.concurrent_unpack += u64::from(dma_ticks / 2);
                }
                self.stream_vif(dma_ticks / 2);
            }
            _ if dma_ticks != 0 => {
                self.gif.drain_one(&mut self.gs);
                self.service_dma(dma_ticks);
            }
            _ => (),
        }
        self.sample_gs_irq();
        if std::mem::take(&mut self.ipu.irq) {
            self.regs.stat |= 1 << 8;
        }
    }
    fn finish_vu1_step(&mut self, result: Result<Option<u16>, u8>) {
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
                self.kick = Some(addr);
            }
            Ok(None) => (),
            Err(_) => {
                if super::debug_env("OBELISK_PS2_VU") {
                    let pc = self.vu1.pc.wrapping_sub(1) as usize & 2047;
                    let pair = &self.vu1.code[pc * 8..pc * 8 + 8];
                    eprintln!("VU1 error at {pc:#x} pair={pair:02x?}");
                }
                self.vu1.running = false;
                self.regs.stat |= 1 << 7
            }
        }
    }
}

#[test]
fn acknowledging_intc_does_not_retrigger_a_held_gs_finish() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.gs.reg(0x61, 0);
    b.advance(1, false, 0);
    assert_eq!(b.regs.stat & 1, 0);
    assert!(b.store(0x12001010, 8, 0xfd00)); // unmask FINISH
    assert_eq!(b.regs.stat & 1, 1);
    assert!(b.store(0x1000f000, 4, 1));
    for _ in 0..8 {
        b.advance(1024, true, 0);
    }
    assert_eq!(b.gs.csr & 2, 2);
    assert_eq!(b.regs.stat & 1, 0);
    assert!(b.store(0x12001000, 8, 2));
    b.gs.reg(0x61, 0);
    b.advance(1, false, 0);
    assert_eq!(b.regs.stat & 1, 1);
}

#[test]
fn masked_vu_max_copies_packed_gif_registers_through_path1() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // MAX.yz copies NREG and the A+D register descriptor into a tag
    // that already has EOP and NLOOP. Losing the descriptor turns
    // the FINISH write into a PRIM write.
    b.vu1.vf[1] = [0x8001, 0, 0, 0];
    b.vu1.vf[2] = [0, 1 << 28, 0xe, 0];
    b.vu1.data[16..32].copy_from_slice(&(0x61u128 << 64).to_le_bytes());
    let code = [
        0x8000033cu32,
        6 << 21 | 2 << 16 | 2 << 11 | 1 << 6 | 0x2b, // MAX.yz vf1, vf2, vf2
        0x03e00800,
        0x2ff, // SQ vf1, 0(vi0) after the register stall
        0x800006fc,
        0x400002ff, // XGKICK vi0, E
        0x8000033c,
        0x2ff,
    ];
    for (dst, word) in b.vu1.code.as_chunks_mut::<4>().0.iter_mut().zip(code) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    b.vu1.start(0);
    // XGKICK issues on cycle six. PATH1 reads the tag one cycle later
    // while the E delay slot runs, then the FINISH payload on cycle eight.
    b.advance(7, false, 0);
    assert_eq!(b.vu1.quad(0), 0xe1000000000008001);
    assert!(!b.vu1.running);
    assert_eq!(b.kick, Some(1));
    assert_eq!(b.gs.csr & 2, 0);
    b.advance(1, false, 1);
    assert_eq!(b.kick, None);
    assert_eq!(b.gs.csr & 2, 2);
}

#[test]
fn vu1_runs_during_path1_but_cannot_replace_a_pending_packet() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let code = [
        0x80000efcu32,
        0x2ff, // XGKICK vi1
        0x10030007,
        0x2ff, // IADDIU vi3, vi0, 7
        0x800016fc,
        0x800002ff, // Immediate with the bit pattern of XGKICK
        0x800016fc,
        0x2ff, // XGKICK vi2
    ];
    for (dst, word) in b.vu1.code.as_chunks_mut::<4>().0.iter_mut().zip(code) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    b.vu1.vi[2] = 12;
    b.vu1.data[..16].copy_from_slice(&0x8000u128.to_le_bytes());
    b.vu1.start(0);
    b.gif.stopped = true;
    b.advance(8, false, 0);
    assert_eq!(b.kick, Some(0));
    assert_eq!(b.vu1.pc, 3);
    assert_eq!(b.vu1.vi[3], 7);
    b.gif.stopped = false;
    b.advance(1, false, 0);
    assert_eq!(b.kick, Some(12));
    assert_eq!(b.vu1.pc, 4);
}

#[test]
fn polling_stops_at_timer_deadline_and_acknowledges_the_event() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // LW/ANDI/BEQZ/NOP polls INTC_STAT for timer 0, then stores the
    // acknowledgement and stops. The register starts clear.
    let code = [
        0x8c220000u32,
        0x30420200,
        0x1040fffd,
        0,
        0xac220000,
        0x1000ffff,
        0,
    ];
    for (dst, w) in b
        .ram
        .as_mut_slice()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(code)
    {
        *dst = w.to_le_bytes();
    }
    m.cpu = cpu_r5900::Cpu::new(0);
    m.cpu.write(1, 0x1000f000);
    b.regs.timers[0] = [0, 0x1c0, 128, 0, 0];
    assert_eq!(b.deadline(1024, 0), 256);
    m.run_budget(&mut 256);
    assert_eq!(m.cpu.pc, 0);
    assert_eq!(m.board.regs.stat & 512, 512);
    assert_eq!(m.board.regs.timers[0][0], 0);
    m.run_budget(&mut 5);
    assert_eq!(m.cpu.pc, 20);
    assert_eq!(m.cpu.gpr[2], 512);
    assert_eq!(m.board.regs.stat & 512, 0);
    assert_eq!(m.credit, 5);
    assert_eq!(m.ticks, 261);
}

#[test]
fn scratchpad_burst_finishes_before_ee_can_reprogram_the_next_destination() {
    let mut m = Machine::new(None, 0).unwrap();
    m.cpu = cpu_r5900::Cpu::new(0);
    m.cpu.write(1, 0x1000d010); // D8_MADR
    m.cpu.write(2, 0x200);
    m.cpu.cop0.regs[11] = 3;
    let b = &mut m.board;
    b.ram.as_mut_slice()[..4].copy_from_slice(&0xac220000u32.to_le_bytes()); // SW r2,0(r1)
    b.scratch.as_mut_slice()[..32].fill(0x55);
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xd010, Some(0x100));
    b.dmac.reg(0xd020, Some(2));
    b.dmac.reg(0xd000, Some(0x100));
    m.run_budget(&mut 4);
    assert_eq!(m.cpu.pc, 0);
    assert_eq!(m.cpu.cop0.regs[9], 4);
    assert_ne!(m.cpu.cop0.regs[13] & 0x8000, 0);
    assert_eq!(&m.board.ram.as_slice()[0x100..0x120], &[0x55; 32]);
    assert_eq!(m.board.dmac.reg(0xd010, None), 0x120);
    m.run_budget(&mut 1);
    assert_eq!(m.cpu.pc, 4);
    assert_eq!(m.board.dmac.reg(0xd010, None), 0x200);
    let dmac = &mut m.board.dmac;
    dmac.reg(0xd420, Some(2));
    dmac.reg(0xd400, Some(0x100));
    assert!(dmac.spr_burst());
    dmac.reg(0xe000, Some(3)); // RELE allows the EE to use the bus.
    assert!(!dmac.spr_burst());
}

#[test]
fn raised_interrupts_reach_the_core_after_a_polling_loop_reads_them() {
    // LW/ANDI/BEQZ/NOP polls INTC_STAT for timer 0 with the interrupt
    // enabled, as sceGsSyncV polls VBON, then spins. Whichever loop
    // instruction the request rises on, the poll reads the bit before the
    // interrupt is taken and acknowledged.
    let code = [0x8c220000u32, 0x30420200, 0x1040fffd, 0, 0x1000ffff, 0];
    for (compare, prescale) in [(128, 0), (128, 1), (129, 0), (129, 1)] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        for (dst, w) in b
            .ram
            .as_mut_slice()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(code)
        {
            *dst = w.to_le_bytes();
        }
        b.regs.mask = 0x200;
        b.regs.timers[0] = [0, 0x1c0, compare, 0, prescale];
        m.cpu = cpu_r5900::Cpu::new(0);
        m.cpu.cop0.regs[12] |= 0x10401;
        m.cpu.write(1, 0x1000f000);
        m.run_budget(&mut 300);
        assert_eq!(m.cpu.gpr[2], 0x200, "compare {compare} prescale {prescale}");
        assert!(matches!(m.cpu.pc, 16 | 20));
        assert_eq!(m.board.regs.stat & 0x200, 0);
        assert_eq!(m.board.regs.irq_wait, 0);
    }
}

#[test]
fn field_mode_changes_preserve_clock_phase() {
    let mut m = Machine::new(None, 0).unwrap();
    let first = m.begin_field();
    let rem = m.fraction;
    m.board.regs.pal = true;
    assert_eq!(m.begin_field(), EE_HZ / 50);
    assert_eq!(m.fraction, rem);
    m.board.regs.pal = false;
    let total = (0..4).fold(first, |ticks, _| ticks + m.begin_field());
    assert_eq!(total, EE_HZ * 1001 / 12000);
    assert_eq!(m.fraction, 0);
}

#[test]
fn vertical_blank_edges_do_not_coincide_or_shift_after_cdvd_yields() {
    for pal in [false, true] {
        let mut m = Machine::new(None, 0x14).unwrap();
        m.board.regs.exit = true;
        m.board.regs.pal = pal;
        // Read one sector so the frontend has to resume this same field.
        let cd = &mut m.board.iop.cdvd;
        for byte in [16, 0, 0, 0, 1, 0, 0, 0] {
            cd.write(5, byte);
        }
        cd.write(4, 8);
        let latency = 8 * cd.ticks_to_read().unwrap();
        m.board.regs.timers[0] = [0, 0x82, 0, 0, 0];
        let mut left = m.begin_field();
        let rate = if pal { 15625 * 1001 } else { 15750000 };
        let final_beam = left * rate % (EE_HZ * 1001);
        let blank = m.board.regs.blank_ticks;
        assert!(blank > latency);
        assert!(matches!(
            m.run_budget(&mut left),
            Some(DiscRequest::User2048(16))
        ));
        assert_eq!(m.beam, u64::from(latency) * rate % (EE_HZ * 1001));
        assert_eq!(m.board.regs.blank_ticks, blank - latency);
        let timer = m.board.regs.timers[0];
        assert_eq!((timer[0], timer[4]), (latency / 512, latency % 512));
        assert_eq!(m.board.regs.stat & 12, 0);
        assert_eq!(m.board.iop.interrupts.status() & 0x801, 0);
        m.board.iop.cdvd.supply(&[0; 2048], true);
        assert_eq!(m.board.deadline(blank, 0), blank - latency);
        assert!(m.run_budget(&mut left).is_none());
        assert_eq!(m.beam, final_beam);
        assert_eq!(m.board.regs.blank_ticks, 0);
        assert_eq!(m.board.regs.stat & 12, 12);
        assert_eq!(m.board.iop.interrupts.status() & 0x801, 0x801);
    }
}

#[test]
fn short_grants_observe_timer_reads_reprogramming_and_interrupts() {
    let mut m = Machine::new(None, 0).unwrap();
    m.cpu = cpu_r5900::Cpu::new(0);
    m.cpu.write(1, 0x10000000);
    m.cpu.write(3, 65530);
    m.cpu.write(5, 0x81);
    m.beam = EE_HZ * 1001 - 9 * 15750000;
    let b = &mut m.board;
    // Keep grants short while VIF1 waits on a local microprogram.
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0x14000000);
    b.regs.timers[0] = [7, 0x280, 0, 0, 0];
    b.regs.timers[1] = [0, 0x1c3, 1, 0, 0]; // HBLANK on tick 9
    b.regs.timers[2] = [0, 0x1c1, 2, 0, 7]; // compare on tick 57
    let words = b.ram.as_mut_slice().as_chunks_mut::<4>().0;
    words[13] = 0x8c220000u32.to_le_bytes(); // LW r2, COUNT
    words[14] = 0xac230000u32.to_le_bytes(); // SW r3, COUNT
    words[32] = 0x8c240000u32.to_le_bytes(); // LW r4 after overflow
    words[33] = 0xac250010u32.to_le_bytes(); // SW r5, MODE selects /16
    words[65] = 0x8c260000u32.to_le_bytes(); // LW r6 after 32 EE cycles
    assert!(m.run_budget(&mut 70).is_none());
    assert_eq!([2, 4, 6].map(|i| m.cpu.gpr[i]), [13, 3, 4]);
    let r = &m.board.regs;
    assert_eq!(r.stat & 0xe00, 0xe00);
    assert_eq!((r.timers[0][0], r.timers[0][4]), (4, 5));
    assert_eq!(r.timers[1][0], 0);
    assert_eq!((r.timers[2][0], r.timers[2][4]), (0, 13));
}

#[test]
fn timer_dividers_preserve_phase_after_short_bus_grants() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for (mode, div) in [(0, 2), (1, 32), (2, 512)] {
        b.regs.timers[0] = [0, mode | 0x1c0, 3, 0, 0];
        let mut elapsed = 0;
        while elapsed < 3 * div {
            let remaining = 3 * div - elapsed;
            assert_eq!(b.deadline(2048, 0), remaining);
            let grant = (1 + elapsed % 13).min(remaining);
            b.advance(grant, false, 0);
            elapsed += grant;
            assert_eq!(b.regs.timers[0][0], elapsed / div % 3);
            assert_eq!(b.regs.timers[0][4], elapsed % div);
        }
        assert_ne!(b.regs.stat & 512, 0);
        b.regs.stat &= !512;
    }
}

#[test]
fn vif_wait_stops_at_iop_dma_and_microprogram_events() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0x14000000);
    // The zero pairs access only VU-local data. The VIF channel cannot
    // finish the pending transfer until its microprogram stops.
    for credit in 0..8 {
        assert_eq!(b.deadline(1024, credit), 8 - credit);
    }
    b.dmac.reg(0xc000, Some(0x104));
    assert_eq!(b.deadline(1024, 0), 8);
    assert!(b.iop.sif.to_ee.push(0));
    assert_eq!(b.deadline(1024, 0), 2);
    b.iop.sif.to_ee.pop();
    b.dmac.reg(0xc000, Some(256)); // immediate completion
    assert_eq!(b.deadline(1024, 1), 1);
    b.dmac.reg(0xc000, Some(0));
    b.dmac.reg(0xa000, Some(257));
    b.gif.mask = true;
    assert_eq!(b.deadline(1024, 0), 2);
    for _ in 0..16 {
        assert!(b.gif.enqueue(0));
    }
    assert_eq!(b.deadline(1024, 0), 8);
    b.gif.mask = false;
    assert_eq!(b.deadline(1024, 0), 2);
    b.dmac.reg(0xa000, Some(0));
    b.gif = Default::default();
    b.kick = Some(10);
    assert_eq!(b.deadline(1024, 0), 2);
    b.kick = None;
    b.vu1.code[4 * 8 + 7] = 0x40; // E
    assert_eq!(b.deadline(1024, 0), 4);
    b.advance(4, false, 0);
    assert_eq!(b.dmac.reg(0x9000, None), 257);
    assert_eq!(b.deadline(1024, 4), 2);
    b.advance(2, false, 0);
    assert!(!b.vu1.running);
    assert_eq!(b.dmac.reg(0x9000, None), 1);
}

#[test]
fn vif_wait_crosses_only_verified_idle_iop_ticks() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.rom = Some(super::firmware::Rom::new().unwrap());
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0x14000000);
    let cpu = cpu_r3000a::Cpu::new(0);
    b.iop.ram.as_mut_slice()[..4].copy_from_slice(&0x08000000u32.to_le_bytes());
    // Keep the next sample observable even when both DMA channels sleep.
    b.iop.store(0x1f90019a, 2, 64);
    // The first grant must establish the timer and sound deadlines.
    assert_eq!(b.device_deadline(16, 0, Some(&cpu)), 8);
    b.iop.advance(1, false);
    for credit in 0..8 {
        assert_eq!(b.device_deadline(64, credit, None), 8 - credit);
        assert_eq!(b.device_deadline(64, credit, Some(&cpu)), 64);
        assert_eq!(b.iop_window, 8 - credit);
    }
    assert_eq!(b.device_deadline(12, 3, Some(&cpu)), 12);
    b.iop.ram.as_mut_slice()[4] = 1;
    assert_eq!(b.device_deadline(16, 3, Some(&cpu)), 5);
    b.iop.ram.as_mut_slice()[4] = 0;
    b.vu1.code[10 * 8 + 7] = 0x40;
    assert_eq!(b.device_deadline(16, 3, Some(&cpu)), 10);
    b.iop.advance(765, false);
    assert_eq!(b.device_deadline(16, 3, Some(&cpu)), 10);
    b.iop.advance(1, false);
    assert_eq!(b.device_deadline(16, 3, Some(&cpu)), 5);
}

#[test]
fn a_vif_wait_observes_blank_edges_and_scalar_changes_to_the_vector_unit() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0x14000000);
    assert!(b.store(0x12001010, 8, 0xfb00)); // unmask HSINT
    assert_eq!(b.deadline(1024, 0), 8);
    assert_eq!(b.local_vu, 8);
    // A plain burst can stop early. Run only the issued cycles and
    // still deliver horizontal blank to the GS interrupt controller.
    b.advance(5, true, 0);
    assert_eq!(b.vu1.pc, 5);
    assert_ne!(b.regs.stat & 1, 0);
    assert_eq!(b.dmac.reg(0x9000, None), 257);
    assert_eq!(b.deadline(1024, 5), 3);
    // A scalar instruction can release the wait after the deadline
    // calculation. The very next half-rate grant must complete the DMA.
    b.vu1.running = false;
    b.advance(1, false, 1);
    assert_eq!(b.vu1.pc, 5);
    assert_eq!(b.dmac.reg(0x9000, None), 1);
}

#[test]
fn path3_image_stream_preserves_fifo_order_and_ee_observation_points() {
    use cpu_r5900::EeBus;

    // Both FIFO extremes occur during an upload. The word at the
    // front must reach the GS before DMA reuses its storage.
    for depth in [1, 16] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.gs.reg(0x50, 2 << 48);
        b.gs.reg(0x52, 80 | 1 << 32);
        b.gs.reg(0x53, 0);
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8020));
        let word = |n: u128| (2 * n) | ((2 * n + 1) << 64);
        for i in 0..depth {
            assert!(b.gif.enqueue(word(i)));
        }
        for i in 0..4 {
            assert!(b.store(0x80 + 16 * i, 16, word(depth + u128::from(i))));
        }
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0xa010, Some(0x80));
        b.dmac.reg(0xa020, Some(8));
        b.dmac.reg(0xa000, Some(257));
        let status = b.gif.status();
        assert_eq!(b.deadline(1024, 0), 8);
        assert!(b.local_ram(0x70, 16));
        assert!(!b.local_ram(0x80, 16));
        assert!(!b.local_ram(0xbf, 1));
        assert!(b.local_ram(0xc0, 16));
        assert_eq!(b.burst_word(0x1000a010), None);
        assert_eq!(b.poll_word(0x1000a020), None);
        b.advance(8, false, 0);
        assert!(b.local_ram(0x80, 16));
        assert_eq!(b.burst_word(0x1000a010), Some(0xc0));
        assert_eq!(b.poll_word(0x1000a020), Some(4));
        assert_eq!(b.gif.status(), status);
        assert_eq!(b.deadline(1024, 0), 2); // stay before completion
        for _ in 0..depth {
            b.gif.drain_one(&mut b.gs);
        }
        b.gs.reg(0x50, 2 << 16);
        b.gs.reg(0x53, 1);
        for i in 0..2 * (depth as u64 + 4) {
            assert_eq!(b.gs.download(), i);
        }
    }
}

#[test]
fn path3_image_grants_stop_for_other_channels_and_packet_boundaries() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xa020, Some(8));
    b.dmac.reg(0xa000, Some(0x105));
    for (tag, limit) in [
        (0xe << 64 | 1 << 60 | 8, 2), // packed A+D
        (2 << 58 | 4, 2),             // last four image words
        (2 << 58 | 5, 8),
    ] {
        b.gif = Default::default();
        b.gif.push(&mut b.gs, 3, tag);
        b.gif.enqueue(0);
        assert_eq!(b.deadline(1024, 0), limit);
    }
    b.dmac.reg(0xe000, Some(13)); // MFIFO
    assert_eq!(b.deadline(1024, 0), 2);
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xa000, Some(0x109)); // interleave
    assert_eq!(b.deadline(1024, 0), 2);
    b.dmac.reg(0xa000, Some(0x101));
    b.dmac.reg(0x9000, Some(0x101));
    assert_eq!(b.deadline(1024, 0), 2);
    b.vif_word(1, 0x14000000);
    b.dmac.reg(0xc000, Some(0x104));
    assert_eq!(b.deadline(1024, 3), 5);
    b.vu1.code[3 * 8 + 7] = 0x40; // E
    assert_eq!(b.deadline(1024, 0), 3);
    assert!(b.iop.sif.to_ee.push(0));
    assert_eq!(b.deadline(1024, 0), 2);
}

#[test]
fn a_vif_download_invalidates_a_repeating_ee_load_in_the_same_budget() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    m.cpu = Cpu::new(0);
    let b = &mut m.board;
    b.rom = Some(super::firmware::Rom::new().unwrap());
    for (i, word) in [
        0x8c010040u32, // LW r1,64(r0)
        0x1420fffe,    // BNE r1,r0,loop
        0,
        0x24020001, // ADDIU r2,r0,1
        0x1000ffff,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(b.store(i as u32 * 4, 4, word.into()));
    }
    assert!(b.store(64, 4, 1));
    // Hold a reverse DMA while local VU1 pairs run. This gives the EE
    // enough short grants to recognize the loop before RAM changes.
    b.vu1.code[768 * 8 + 7] = 0x40;
    b.vif_word(1, 0x14000000);
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9010, Some(64));
    b.dmac.reg(0x9020, Some(1));
    b.dmac.reg(0x9000, Some(256));
    let mut left = 1024;
    assert!(m.run_budget(&mut left).is_none());
    assert_eq!(m.board.load(64, 4), Some(0));
    assert_eq!(m.cpu.gpr[2], 1);
}

#[test]
fn local_merge_transfers_preserve_iop_grants_across_clock_phases() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for credit in 0..8 {
        let until_tick = 8 - credit;
        for (prefix, budget, expected) in [
            (0, until_tick, until_tick),
            (0, 128, 1),
            (until_tick - 1, 128, until_tick),
            (until_tick, 128, until_tick),
            (184, 296, 184), // 23 IOP clocks before the transfer
        ] {
            let mut cpu = Cpu::new(0);
            cpu.gpr[1] = 1024;
            b.ram.as_mut_slice()[..1024].fill(0);
            assert!(b.store(1024, 4, 0x12345678));
            assert!(b.store(prefix * 4, 4, 0x88220003)); // LWL
            let limit = b.device_deadline(budget, credit, None);
            assert_eq!(cpu.run_plain_until_scalar(b, limit), expected);
            assert_eq!(cpu.gpr[2], if expected > prefix { 0x12345678 } else { 0 });
        }
    }
}

#[test]
fn dma_pointer_loads_retire_in_bursts_but_never_pop_a_fifo() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(9));
    b.dmac.reg(0x9010, Some(0x80001230));
    b.dmac.reg(0x9020, Some(2));
    b.dmac.reg(0x9030, Some(0x80001250));
    b.dmac.reg(0x9000, Some(0x10000105));
    b.dmac.reg(0xd010, Some(0x80002220));
    let mut cpu = Cpu::new(0);
    cpu.gpr[1] = 0x10009000;
    cpu.gpr[2] = 0x1000d000;
    cpu.gpr[3] = 0x10007000;
    for (index, word) in [0x8c240030u32, 0x8c450010, 0x8c660000]
        .into_iter()
        .enumerate()
    {
        assert!(b.store(index as u32 * 4, 4, word.into()));
    }
    assert_eq!(cpu.run_plain_until_scalar(b, 3), 2);
    assert_eq!(cpu.pc, 8);
    assert_eq!(cpu.gpr[4] as u64, 0xffff_ffff_8000_1230);
    assert_eq!(cpu.gpr[5] as u64, 0xffff_ffff_8000_2220);
    assert_eq!(b.dmac.reg(0x9030, None), 0x80001230);
}

#[test]
fn vif_payload_grants_stop_before_ee_observations_and_completion() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9010, Some(0x80));
    b.dmac.reg(0x9020, Some(8));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0xec050000); // V4-32 with interrupt
    for i in 0..5 {
        assert!(b.store(0x80 + 16 * i, 16, u128::from(i + 1)));
    }
    for phase in 0..8 {
        assert_eq!(b.deadline(1024, phase), 8 - phase);
    }
    b.vif[1].regs[4] = 0x0201; // STCYCL fill can consume fewer words
    assert_eq!(b.deadline(1024, 0), 2);
    b.vif[1].regs[4] = 0;
    b.vu1.running = true;
    assert_eq!(b.deadline(1024, 0), 2);
    b.vu1.running = false;
    for ctrl in [0x100, 0x109] {
        // reverse and interleave DMA
        b.dmac.reg(0x9000, Some(ctrl));
        assert_eq!(b.deadline(1024, 0), 2);
    }
    b.dmac.reg(0x9000, Some(257));
    b.kick = Some(0);
    assert_eq!(b.deadline(1024, 0), 2);
    b.kick = None;
    b.dmac.reg(0xc000, Some(256));
    assert_eq!(b.deadline(1024, 0), 2);
    b.dmac.reg(0xc000, Some(0));
    assert_eq!(b.deadline(1024, 1), 7);
    assert!(b.local_ram(0x70, 16));
    assert!(!b.local_ram(0x80, 16));
    assert!(!b.local_ram(0xbf, 1));
    assert!(b.local_ram(0xc0, 16));
    assert_eq!(b.burst_word(0x10009010), None);
    assert_eq!(b.poll_word(0x10009020), None);
    assert_eq!(b.poll_word(0x10009030), Some(0));
    assert_eq!(b.plain(0x11008000), None);
    assert_eq!(b.plain(0x1100c000), None);
    b.advance(3, false, 1); // EE stopped early, after two grants
    assert_eq!(b.poll_word(0x10009010), Some(0xa0));
    assert_eq!(b.poll_word(0x10009020), Some(6));
    assert_eq!(b.plain(0x1100c000), Some(1));
    assert_eq!(b.deadline(1024, 4), 4);
    b.advance(4, false, 0);
    assert_eq!(b.vu1.quad(3), 4);
    assert!(!b.vif[1].irq);
    assert_eq!(b.deadline(1024, 0), 2);
    b.advance(2, false, 0);
    assert_eq!(b.vu1.quad(4), 5);
    assert!(b.vif[1].irq);
    assert_ne!(b.regs.stat & 32, 0);
}

#[test]
fn vif_mfifo_grants_preserve_the_producer_and_tag_address() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(9));
    b.dmac.reg(0xe040, Some(0xf0));
    b.dmac.reg(0xe050, Some(0x100));
    b.dmac.reg(0x9010, Some(0x180));
    b.dmac.reg(0x9020, Some(16));
    b.dmac.reg(0x9030, Some(0x140));
    b.dmac.reg(0x9000, Some(0x10000105)); // CNT
    b.vif_word(1, 0x6c100000);
    b.dmac.reg(0xd010, Some(0x1b0));
    assert_eq!(b.deadline(1024, 0), 6);
    assert_eq!(b.poll_word(0x10009030), None);
    b.advance(6, false, 0);
    assert_eq!(b.poll_word(0x10009030), Some(0x1b0));
    assert_eq!(b.deadline(1024, 0), 2); // empty
    b.dmac.reg(0xd010, Some(0x130));
    b.dmac.reg(0x9010, Some(0x1d0));
    assert_eq!(b.deadline(1024, 0), 4); // stop before wrap
    b.dmac.reg(0x9000, Some(0x30000105)); // REF
    assert_eq!(b.deadline(1024, 0), 8);
    assert_eq!(b.poll_word(0x10009030), Some(0x140));
    b.dmac.reg(0xd010, Some(0x140));
    assert_eq!(b.deadline(1024, 0), 2); // next tag at producer
}

#[test]
fn path1_reads_see_vif_uploads_on_their_actual_bus_cycle() {
    use cpu_r5900::EeBus;
    use emu_common::state::{State, Stream};
    let run = |phase: u32, dest: u32, single: bool| {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        // Packed ST records leave the last Q in the GIF state. An upload to
        // the same VU quadword can reach it before or after the last read.
        assert!(!b.gif.push(&mut b.gs, 1, 2u128 << 64 | 1 << 60 | 0x8010));
        b.kick = Some(0);
        for i in 0..4 {
            assert!(b.store(0x80 + 16 * i, 16, u128::from(i + 1) << 64));
        }
        b.vif_word(1, 0x6c100000 | dest);
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x80));
        b.dmac.reg(0x9020, Some(8));
        b.dmac.reg(0x9000, Some(257));
        let n = 8 - phase;
        if single {
            for tick in 0..n {
                b.advance(1, false, (tick + phase) & 1);
            }
        } else {
            assert_eq!(b.deadline(1024, phase), n);
            b.advance(n, false, phase);
        }
        assert_eq!(b.kick, Some(n as u16));
        assert_eq!(b.dmac.reg(0x9020, None), 4);
        assert_eq!(b.vu1.quad(dest as u16 + 3), 4 << 64);
        let mut state = [0; 128];
        b.gif.state(&mut Stream::Write(&mut state)).unwrap();
        state
    };
    for phase in [0, 1] {
        let last = 7 - phase;
        let early = run(phase, last, true);
        let late = run(phase, last - 3, true);
        assert_ne!(early, late);
        assert_eq!(run(phase, last, false), early);
        assert_eq!(run(phase, last - 3, false), late);
    }
}

#[test]
fn path1_grants_end_before_address_data_registers_and_eop() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.kick = Some(0);
    b.vif_word(1, 0x11000000); // FLUSH
    for (mode, reg, count, ticks) in [
        (0, 2, 9, 8),
        (0, 2, 8, 2),
        (0, 14, 9, 2),
        (1, 1, 17, 8),
        (1, 1, 16, 2),
    ] {
        b.gif = Default::default();
        let tag = (reg as u128) << 64 | 1 << 60 | (mode as u128) << 58 | 0x8000 | count as u128;
        assert!(!b.gif.push(&mut b.gs, 1, tag));
        assert_eq!(b.deadline(1024, 0), ticks);
    }
}

#[test]
fn direct_images_preserve_partial_words_and_the_dma_phase() {
    use cpu_r5900::EeBus;
    use emu_common::state::{State, Stream};
    for prefix in 0..4 {
        for phase in [0, 1] {
            let run = |single: bool| {
                let mut m = Machine::new(None, 0).unwrap();
                let b = &mut m.board;
                b.gs.reg(0x50, 1 << 48);
                b.gs.reg(0x52, 16 | 1 << 32);
                b.gs.reg(0x53, 0);
                assert!(!b.gif.push(&mut b.gs, 2, 2 << 58 | 0x8005));
                b.vif_word(1, 0x50000008 | phase << 24);
                for w in 0..prefix {
                    b.vif_word(1, 0x1000 + w);
                }
                for w in 0..16 {
                    assert!(b.store(0x80 + w * 4, 4, u128::from(0x1000 + prefix + w)));
                }
                b.dmac.reg(0xe000, Some(1));
                b.dmac.reg(0x9010, Some(0x80));
                b.dmac.reg(0x9020, Some(8));
                b.dmac.reg(0x9000, Some(257));
                let ticks = 8 - phase;
                if single {
                    for i in 0..ticks {
                        b.advance(1, false, (i + phase) & 1);
                    }
                } else {
                    assert_eq!(b.deadline(1024, phase), ticks);
                    assert!(!b.local_ram(0xb0, 16));
                    assert_eq!(b.burst_word(0x10009010), None);
                    b.advance(ticks, false, phase);
                }
                assert_eq!(b.dmac.reg(0x9020, None), 4);
                assert_eq!(b.deadline(1024, 0), 2); // next word is EOP
                b.gs.reg(0x50, 1 << 16);
                b.gs.reg(0x53, 1);
                for i in 0..8u64 {
                    let lo = 0x1000 + 2 * i;
                    assert_eq!(b.gs.download(), lo | (lo + 1) << 32);
                }
                let mut state = [0; 512];
                let mut out = Stream::Write(&mut state);
                b.vif[1].state(&mut out).unwrap();
                b.gif.state(&mut out).unwrap();
                state
            };
            assert_eq!(run(false), run(true));
        }
    }
}

#[test]
fn packed_direct_stops_before_signal_finish_and_label() {
    use cpu_r5900::EeBus;
    for prefix in 0..4 {
        for id in 0x60..=0x62 {
            let mut m = Machine::new(None, 0).unwrap();
            let b = &mut m.board;
            assert!(!b.gif.push(&mut b.gs, 2, 14 << 64 | 1 << 60 | 0x8010));
            b.vif_word(1, 0x51000010);
            // Address of the third A+D write can already be in the
            // second DMA quadword when the decoder holds three words.
            let word = |i| match i {
                8 => 0xabcd,
                9 => u32::MAX,
                10 => id,
                _ => 0,
            };
            for i in 0..prefix {
                b.vif_word(1, word(i));
            }
            for i in 0..16 {
                assert!(b.store(0x80 + i * 4, 4, u128::from(word(prefix + i))));
            }
            b.dmac.reg(0xe000, Some(1));
            b.dmac.reg(0x9010, Some(0x80));
            b.dmac.reg(0x9020, Some(8));
            b.dmac.reg(0x9000, Some(257));
            let csr = b.gs.csr;
            assert_eq!(b.deadline(1024, 0), 4);
            b.advance(4, false, 0);
            assert_eq!(b.gs.csr, csr);
            assert_eq!(b.gs.siglbl, 0);
            assert_eq!(b.deadline(1024, 4), 2);
            b.advance(2, false, 0);
            match id {
                0x60 => assert_eq!(b.gs.siglbl, 0xabcd),
                0x61 => assert_ne!(b.gs.csr & 2, 0),
                _ => assert_eq!(b.gs.siglbl, 0xabcd << 32),
            }
        }
    }
}

#[test]
fn path3_grants_inspect_live_packed_addresses_before_refilling_the_fifo() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0xa020, Some(8));
    b.dmac.reg(0xa000, Some(0x101));
    let packed = 14u128 << 64 | 1 << 60 | 0x8009;
    for (tag, addresses, limit) in [
        (packed, [1u8, 2, 3, 4], 8),
        (packed, [1, 2, 3, 0x61], 2),
        (1 << 58 | 1 << 60 | 8, [0; 4], 2), // final REGLIST word
        (1 << 58 | 1 << 60 | 9, [0; 4], 8),
    ] {
        b.gif = Default::default();
        assert!(!b.gif.push(&mut b.gs, 3, tag));
        for id in addresses {
            assert!(b.gif.enqueue(u128::from(id) << 64));
        }
        assert_eq!(b.deadline(1024, 0), limit);
    }
}

#[test]
fn long_dma_windows_protect_source_and_stop_at_the_last_word() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.rom = Some(super::firmware::Rom::new().unwrap());
    let cpu = cpu_r3000a::Cpu::new(0);
    b.iop.ram.as_mut_slice()[..4].copy_from_slice(&0x08000000u32.to_le_bytes());
    b.iop.advance(1, false);
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9010, Some(0x400));
    b.dmac.reg(0x9020, Some(65));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0xec410000);
    assert_eq!(b.device_deadline(512, 0, Some(&cpu)), 128);
    assert!(!b.local_ram(0x7f0, 16));
    assert!(b.local_ram(0x800, 16));
    b.advance(128, false, 0);
    assert!(!b.vif[1].irq);
    assert_eq!(b.dmac.reg(0x9020, None), 1);
    assert_eq!(b.device_deadline(512, 0, Some(&cpu)), 2);
    b.advance(2, false, 0);
    assert!(b.vif[1].irq);
}

#[test]
fn adjacent_merge_operations_stop_at_the_original_iop_edge() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for n in 0..6 {
        assert!(b.store(n * 4, 4, 0x88220003));
    }
    for phase in 0..8 {
        let mut cpu = Cpu::new(0);
        cpu.gpr[1] = 1024;
        let limit = b.device_deadline(512, phase, None);
        assert_eq!(cpu.run_plain_until_scalar(b, limit), 6.min(8 - phase));
    }
}

#[test]
fn concurrent_unpack_respects_wrapped_vu_reads_and_the_bus_phase() {
    let setup = |addr: u32| {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x400));
        b.dmac.reg(0x9020, Some(12));
        b.dmac.reg(0x9000, Some(257));
        b.vif_word(1, 0x6c0c0000 | addr);
        b.ram.as_mut_slice()[0x400..0x500].fill(0x5a);
        b.vu1.start(0);
        m
    };
    // Zero pairs conservatively access QW0. A wrapped upload includes it.
    for phase in 0..=1 {
        for addr in [0, 1022] {
            assert_eq!(setup(addr).board.deadline(16, phase), 2 - phase);
        }
        let mut fast = setup(512);
        let mut slow = setup(512);
        let ticks = 8 - phase;
        assert_eq!(fast.board.deadline(16, phase), ticks);
        fast.board.advance(ticks, false, phase);
        for i in 0..4 {
            let credit = if i == 0 { phase } else { 0 };
            slow.board.advance(2 - credit, false, credit);
        }
        let b = &mut fast.board;
        assert_eq!(b.vu1.data, slow.board.vu1.data);
        assert_eq!(b.vu1.pc, slow.board.vu1.pc);
        assert_eq!(b.vif[1].regs, slow.board.vif[1].regs);
        for addr in [0x9010, 0x9020] {
            assert_eq!(b.dmac.reg(addr, None), slow.board.dmac.reg(addr, None));
        }
    }
}

#[test]
fn validated_wait_follows_live_branches_and_stops_before_an_event() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.rom = Some(super::firmware::Rom::new().unwrap());
    b.iop.ram.as_mut_slice()[..4].copy_from_slice(&0x08000000u32.to_le_bytes());
    b.iop.advance(1, false);
    let cpu = cpu_r3000a::Cpu::new(0);
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vif_word(1, 0x14000000);
    // Branch over the first E (at 2), executing a delay slot at 1.
    b.vu1.code[..4].copy_from_slice(&0x40000003u32.to_le_bytes());
    b.vu1.code[2 * 8 + 7] = 0x40;
    b.vu1.code[202 * 8 + 7] = 0x40;
    let limit = b.grant_deadline(512, 0, Some(&cpu), true);
    assert!(limit > 200);
    assert_eq!(b.wait_grant(limit), 200);
    assert_eq!(b.vu1.pc, 202);
    b.advance(200, false, 0);
    assert_eq!(b.vu1.pc, 202);
    assert!(b.vu1.running);
    assert_eq!(b.dmac.reg(0x9000, None), 257);
    b.grant_deadline(512, 0, Some(&cpu), true);
    assert_eq!(b.wait_grant(16), 2);
    b.advance(2, false, 0);
    assert!(!b.vu1.running);
}
