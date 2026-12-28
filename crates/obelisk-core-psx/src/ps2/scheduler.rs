use super::{Board, DiscRequest, EE_HZ, Halt, Machine};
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
        // EXTWRITE changes take effect on the next field. A CDVD resume
        // continues the same line counter without relatching the command.
        self.board.regs.feedback_line = (self.board.gs.display[13] & 1) as u16;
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
        // Accumulate the grants until the first observable tick.
        let mut timer_ticks = 0;
        let mut timer_limit = b.timer_deadline();
        // The line deadline is invariant across short grants. Keep the
        // fractional beam position for mid-line resets and CDVD yields.
        let rate = |pal| if pal { 15625 * 1001 } else { 15750000 };
        let mut beam_rate = rate(b.regs.pal);
        let mut hblank_in = (EE_HZ * 1001 - self.beam).div_ceil(beam_rate);
        while *left > 0 {
            b.horizon = (*left).min(u64::from(u32::MAX)) as u32;
            let until = (*left).min(hblank_in).min(u64::from(u32::MAX >> 4)) as u32;
            let mut budget = b.grant_deadline(
                until.min(1024).min(timer_limit),
                self.credit,
                if bps.is_empty() { until } else { 0 },
            );
            #[cfg(feature = "ps2-debug")]
            let watch_pc = self.cpu.pc;
            #[cfg(feature = "ps2-debug")]
            if !watches.is_empty() {
                budget = 1;
            }
            // Lines fall at once but rise IRQ_LATENCY cycles after the
            // request, so an acknowledged request never reaches the core.
            let request = b.requests();
            let mut late = request & !(self.cpu.cop0.regs[13] >> 10);
            for (n, wait) in b.regs.irq_wait.iter_mut().enumerate() {
                if late >> n & 1 == 0 {
                    *wait = 0;
                } else if u32::from(*wait) >= IRQ_LATENCY {
                    *wait = 0;
                    late ^= 1 << n;
                } else {
                    budget = budget.min(IRQ_LATENCY - u32::from(*wait));
                }
            }
            let line = request & !late;
            self.cpu.irq(line & 1 != 0, line & 2 != 0);
            // A line without a request may start its delay in this grant.
            b.lines = !request & 3;
            let mut spent;
            if b.dmac.spr_burst() {
                // Fetches use the bus in this cacheless interpreter.
                spent = b.hold(budget);
                self.cpu.cop0.tick(spent);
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
                    spent = if b.rom.is_some() && !b.lockstep() {
                        let n = wait.advance(&mut self.cpu, b, budget, true);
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
                        budget = b.burst_window(budget, b.lines & self.cpu.cop0.enabled_lines());
                        #[cfg(feature = "ps2-debug")]
                        {
                            spent = if let Some(p) = &mut self.profile {
                                let visit = |a, w| p.visit(a, w);
                                self.cpu.run_observed(b, budget, visit)
                            } else {
                                self.cpu.run_plain_until_scalar(b, budget)
                            };
                        }
                        #[cfg(not(feature = "ps2-debug"))]
                        {
                            spent = self.cpu.run_plain_until_scalar(b, budget);
                        }
                        b.used_window(budget, spent);
                        if b.polled.take() {
                            wait.expect(self.cpu.pc);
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
                        let step =
                            if Board::return_from_handler(&mut self.cpu, &mut self.interrupted) {
                                Step::Retired
                            } else {
                                self.cpu.step(b)
                            };
                        if let Step::Exception(code) = step {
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
                        spent = 1;
                    }
                } else {
                    spent = b.hold(budget);
                }
            } else {
                spent = b.hold(budget);
            }
            #[cfg(feature = "ps2-metrics")]
            {
                b.metrics.grants[match budget.min(spent.max(1)) {
                    0..=2 => 0,
                    3..=8 => 1,
                    9..=32 => 2,
                    _ => 3,
                }] += 1;
            }
            *left -= spent as u64;
            #[cfg(feature = "ps2-debug")]
            if let Some(p) = &mut self.profile {
                p.record(b, budget, spent);
                if b.vu1_running() {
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
            // A device request can predate the end of the grant, unlike the
            // timer events which define it.
            b.advance_devices(spent, hblank, self.credit & 1);
            if hblank && b.regs.feedback_line != 0 {
                b.feedback_hblank();
            }
            for (n, wait) in b.regs.irq_wait.iter_mut().enumerate() {
                if late >> n & 1 != 0 {
                    *wait += spent as u16;
                } else if let Some(at) = b.raised[n] {
                    *wait = (spent - at).min(IRQ_LATENCY) as u16;
                }
            }
            timer_ticks += spent;
            timer_limit -= spent;
            if timer_limit == 0 || hblank {
                b.advance_timers(timer_ticks, hblank);
                timer_ticks = 0;
                timer_limit = b.timer_deadline();
            }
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
            #[cfg(feature = "ps2-debug")]
            let previous = b.iop.interrupts.status();
            #[cfg(feature = "ps2-metrics")]
            if !hblank && ticks < b.iop.clock_limit {
                b.metrics.deferred += u64::from(ticks);
            }
            let request = b.clock_iop(ticks, hblank, &bps);
            #[cfg(feature = "ps2-debug")]
            if let Some(output) = b.iop.tty.as_mut()
                && !output.is_empty()
            {
                for (at, len) in output.drain(..) {
                    if let Some(buf) = b
                        .ram
                        .as_slice()
                        .get(at as usize..)
                        .and_then(|buf| buf.get(..len as usize))
                    {
                        super::iop_bus::print_tty(buf);
                    }
                }
            }
            #[cfg(feature = "ps2-debug")]
            if trace_iop_irq && previous != b.iop.interrupts.status() {
                eprintln!(
                    "IOP IRQ t={} pc={:#010x} status={previous:#010x}->{:#010x} grant={ticks} ee={:#010x}",
                    self.ticks / 8,
                    b.iop_cpu.pc(),
                    b.iop.interrupts.status(),
                    self.cpu.pc,
                );
            }
            if b.regs.blank_ticks != 0 {
                b.regs.blank_ticks -= spent;
                if b.regs.blank_ticks == 0 {
                    b.end_blank();
                }
            }
            if let Some(request) = request {
                if timer_ticks != 0 {
                    b.advance_timers(timer_ticks, false);
                }
                wait.sync(&mut self.cpu);
                b.sync_iop();
                b.iop.sync_clocks();
                return Some(request);
            }
        }
        if timer_ticks != 0 {
            b.advance_timers(timer_ticks, false);
        }
        wait.sync(&mut self.cpu);
        b.sync_iop();
        b.iop.sync_clocks();
        if b.regs.feedback_line != 0 {
            // The requested area did not fit in this field's beam model.
            emu_common::probe::gap("GS-EXTWRITE-incomplete", b.gs.display[12] as u32 & 0x7fffff);
            b.regs.feedback_line = 0;
        }
        b.gs.csr ^= 1 << 13;
        b.gs.csr |= 8;
        b.sample_gs_irq();
        b.regs.stat |= 4;
        b.iop.interrupts.latch(1 | b.iop.timers.vblank(true) as u32);
        None
    }
}
impl Board {
    #[cold]
    fn feedback_hblank(&mut self) {
        if self.gs.feedback_line(self.regs.feedback_line - 1) {
            self.regs.feedback_line = 0;
            self.gs.csr |= 16;
            self.sample_gs_irq();
        } else {
            self.regs.feedback_line = self.regs.feedback_line.saturating_add(1);
        }
    }

    fn end_blank(&mut self) {
        self.iop.sync_clocks();
        self.iop
            .interrupts
            .latch(1 << 11 | self.iop.timers.vblank(false) as u32);
        self.regs.stat |= 1 << 3;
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
    // The EE window of a grant, with no interrupt input enabled.
    #[cfg(test)]
    fn deadline(&mut self, limit: u32, credit: u32) -> u32 {
        let limit = self.grant_deadline(limit.min(self.timer_deadline()), credit, 0);
        self.burst_window(limit, 0)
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
            // Equality is tested on the 16-bit counter. The transition
            // from 0xffff to zero matches COMP=0 even with overflow
            // interrupts disabled. A counter already at zero has no edge.
            let compare = if t[2] == 0 {
                value >= 65536
            } else {
                t[0] < t[2] && value >= t[2]
            };
            if compare {
                if t[1] & 0x500 == 0x100 {
                    self.regs.stat |= 1 << (9 + n);
                    t[1] |= 1024
                }
                if t[1] & 64 != 0 && t[2] != 0 {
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
    for (dst, word) in b.vu1.code_mut().as_chunks_mut::<4>().0.iter_mut().zip(code) {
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
    for (dst, word) in b.vu1.code_mut().as_chunks_mut::<4>().0.iter_mut().zip(code) {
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
        assert_eq!(m.board.regs.irq_wait, [0; 2]);
    }
}

#[test]
fn a_polling_loop_sees_dma_data_on_its_actual_bus_cycle() {
    // LW/BEQZ/NOP polls a word that scratchpad DMA replaces, and then
    // counts in r3 until the time is up.
    let code = [0x8c220000u32, 0x1040fffe, 0, 0x24630001, 0x1000fffe, 0];
    for (channel, index) in [(0xd000, 0), (0xd000, 30), (0xd400, 7), (0xd400, 63)] {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            let b = &mut m.board;
            b.lockstep = lockstep;
            let words = b.ram.as_mut_slice().as_chunks_mut::<4>().0;
            for (dst, w) in words.iter_mut().zip(code) {
                *dst = w.to_le_bytes();
            }
            let target = if channel == 0xd000 {
                b.scratch.as_mut_slice()[..1024].fill(1);
                0x1000
            } else {
                b.ram.as_mut_slice()[0x1000..0x1400].fill(1);
                0x70000000
            };
            b.dmac.reg(0xe000, Some(3)); // The EE can use the bus.
            b.dmac.reg(channel + 0x10, Some(0x1000));
            b.dmac.reg(channel + 0x20, Some(64));
            b.dmac.reg(channel, Some(0x100));
            m.cpu = cpu_r5900::Cpu::new(0);
            m.cpu.write(1, target + 16 * index);
            m.run_budget(&mut 400);
            assert_eq!(m.cpu.gpr[2], 0x01010101);
            (m.cpu.gpr[3], m.cpu.pc)
        };
        assert_eq!(run(false), run(true), "{channel:x}, quadword {index}");
    }
}

#[cfg(test)]
impl Board {
    fn write_words(&mut self, at: u32, words: &[u32]) {
        let to = self.ram.as_mut_slice()[at as usize..]
            .as_chunks_mut::<4>()
            .0;
        for (dst, w) in to.iter_mut().zip(words) {
            *dst = w.to_le_bytes();
        }
    }
}

/// Let the EE run a program and take interrupts. The handler adds up when it
/// ran and asks for the next interrupt from Compare. It then acknowledges,
/// resumes both VIFs, and lets SPR_FROM replace data just ahead of VIF1.
/// Registers 26 to 28 hold the time to the next interrupt, the quadwords to
/// replace, and their distance. 17, 22 and 23 point to the devices.
#[cfg(test)]
fn interruptible(m: &mut Machine, program: &[u32], registers: &[(usize, u64)]) {
    let handler = [
        0x26940001u32, // ADDIU r20, r20, 1
        0x40154800,    // MFC0 r21, Count
        0x02759821,    // ADDU r19, r19, r21
        0x02baa821,    // ADDU r21, r21, r26
        0x40955800,    // MTC0 r21, Compare
        0x8ef5e010,    // LW r21, D_STAT
        0x32b5ffff,    // ANDI r21, r21, 0xffff
        0xaef5e010,    // SW r21, D_STAT
        0x8ef5f000,    // LW r21, INTC_STAT
        0xaef5f000,    // SW r21, INTC_STAT
        0x8ef59010,    // LW r21, D1_MADR
        0x02bca821,    // ADDU r21, r21, r28
        0xaef5d010,    // SW r21, D8_MADR
        0xaefbd020,    // SW r27, D8_QWC
        0xaef8d000,    // SW r24, D8_CHCR
        0xaed93810,    // SW r25, VIF0_FBRST
        0xaed93c10,    // SW r25, VIF1_FBRST
        0x8e351000,    // LW r21, GS_CSR
        0x32b5001f,    // ANDI r21, r21, 31
        0xae351000,    // SW r21, GS_CSR
        0x42000018,    // ERET
    ];
    let trap = [
        0x40156800u32, // MFC0 r21, Cause
        0x02759821,    // ADDU r19, r19, r21
        0x40157000,    // MFC0 r21, EPC
        0x26b50004,    // ADDIU r21, r21, 4
        0x40957000,    // MTC0 r21, EPC
        0x42000018,    // ERET
    ];
    let b = &mut m.board;
    b.rom = Some(super::firmware::Rom::new().unwrap());
    b.iop_cpu = cpu_r3000a::Cpu::new(0);
    b.write_words(0x180, &trap);
    b.write_words(0x200, &handler);
    b.write_words(0x1000, program);
    m.cpu = cpu_r5900::Cpu::new(0x80001000);
    m.cpu.cop0.regs[12] = 0x70018c01;
    m.cpu.cop0.regs[11] = 50;
    let fixed = [
        (17, 0x12000000),
        (22, 0x10000000),
        (23, 0x10010000),
        (24, 0x100),
        (25, 8),
    ];
    for &(r, v) in fixed.iter().chain(registers) {
        m.cpu.write(r, v);
    }
}
#[cfg(test)]
const COUNT: [u32; 4] = [
    0x25080001, // ADDIU r8, r8, 1
    0x01685821, // ADDU r11, r11, r8
    0x1000fffd, // B to the ADDIU
    0,
];

#[test]
fn interrupts_reach_the_ee_on_their_actual_cycle() {
    use super::vif::{Random, packets};
    // Look at the commands and replace some.
    let walk = [
        0x25080001u32, // ADDIU r8, r8, 1
        0x8d2a0000,    // LW r10, 0(r9)
        0x016a5826,    // XOR r11, r11, r10
        0xad2c0008,    // SW r12, 8(r9)
        0x25290490,    // ADDIU r9, r9, 0x490
        0x312d7ff0,    // ANDI r13, r9, 0x7ff0
        0x1000fff9,    // B to the ADDIU
        0x01ae4825,    // OR r9, r13, r14
    ];
    const CHAIN: u32 = 0x10000;
    let mut random = Random(0xfbd64a0f);
    let mut taken = 0;
    for round in 0..48 {
        let seed = random.next();
        let run = |lockstep| {
            let mut random = Random(seed);
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            m.credit = random.below(8) as u32;
            // QMFC2.I, CFC2.I, QMTC2.I, CTC2.I and VADD wait for VU0.
            let waits = [
                0x482a0801u32,
                0x484a8001,
                0x48aa0801,
                0x48ca0801,
                0x4be20868,
            ];
            let start = 0x4a000038 | (random.below(512) as u32) << 6;
            let mut wait = || waits[random.below(5)];
            let launch = [
                start,      // VCALLMS
                0x25080001, // ADDIU r8, r8, 1
                wait(),
                0x400a4800, // MFC0 r10, Count
                0x016a5826, // XOR r11, r11, r10
                wait(),
                0x400a4800, // MFC0 r10, Count
                0x1000fff8, // B to the VCALLMS
                0x016a5821, // ADDU r11, r11, r10
            ];
            // What a kernel does, in any order.
            let parts = [
                start,
                wait(),
                0x0000000c, // SYSCALL
                0x42000039, // DI
                0x42000038, // EI
                0x42000038,
                0x408f6000, // MTC0 r15, Status
                0x40906000, // MTC0 r16, Status
                0x400a6800, // MFC0 r10, Cause
                0x400a6800,
                0x400a4800, // MFC0 r10, Count
                0x016a5826, // XOR r11, r11, r10
                0x016a5821, // ADDU r11, r11, r10
                0x41000002, // BC0F and BC0T
                0x41010002,
                0,
            ];
            let mut system = [0; 100];
            system[..98].fill_with(|| parts[random.below(16)]);
            system[98] = 0x1000ff9d; // B to the start
            // Wait until a register or a word of DMA data changes, and add
            // up the values and the times.
            let mut load = |r: u32| {
                let device = [
                    (22, 0x3800), // VIF0_STAT
                    (22, 0x3c00), // VIF1_STAT
                    (22, 0x3020), // GIF_STAT
                    (17, 0x1000), // GS_CSR
                    (23, 0xe010), // D_STAT
                    (23, 0xf000), // INTC_STAT
                    (23, 0xf230), // SB_SMFLG
                    (23, 0xd000), // D8
                    (23, 0x9000), // D1
                    (23, 0x8000), // D0
                    (14, random.below(0x800) << 4),
                ];
                let (base, mut at) = device[random.below(11)];
                if matches!(at, 0xd000 | 0x9000 | 0x8000) {
                    at += random.below(4) << 4; // CHCR, MADR, QWC and TADR
                }
                0x8c000000 | base << 21 | r << 16 | at as u32
            };
            let first = load(10);
            let second = [load(12), 0, 0x00006021][random.below(3)]; // or ADDU r12, r0, r0
            let polls = [
                first,
                second,
                0x316b7fff | [0, 1 << 15][random.below(2)], // ANDI r11, r11, mask
                0x114dfffc,                                 // BEQ r10, r13 to the first load
                [0, 0x018a6026, second][random.below(3)],   // XOR r12, r12, r10
                0x000b6140,                                 // SLL r12, r11, 5
                0x016c5821,                                 // ADDU r11, r11, r12
                0x016a5826,                                 // XOR r11, r11, r10
                0x400c4800,                                 // MFC0 r12, Count
                0x016c5826,                                 // XOR r11, r11, r12
                0x01406821,                                 // ADDU r13, r10, r0
                [0, 0, 0xaeeaf000, 0xaeeae010][random.below(4)], // SW r10 to INTC_STAT or D_STAT
                0x1000fff3,                                 // B to the start
                0,
            ];
            let programs = [
                &walk[..],
                &launch,
                &COUNT,
                &[0x1000ffff, 0],
                &system,
                &polls,
            ];
            let replaced = [1, 1, 8, 60][random.below(4)];
            interruptible(
                &mut m,
                programs[round % 6],
                &[
                    (15, 0x70018c01),
                    (16, [0x70010401, 0x70010801, 0x70008c01][random.below(3)]),
                    (9, 0x80000000 + u64::from(CHAIN)),
                    (12, u64::from(random.command())),
                    (14, 0x80000000 + u64::from(CHAIN)),
                    (26, [97, 300, 5000][random.below(3)]),
                    (27, replaced),
                    (28, 16 << random.below(5)),
                ],
            );
            let b = &mut m.board;
            // VIF1 follows a chain, with commands in its tags or without.
            let inside = random.below(2) == 0;
            let mut stream = packets(&mut random, 1, 12000, |_| ()).0.into_iter();
            let (mut at, mut far) = (CHAIN, 0x40000);
            while at < CHAIN + 0x7f00 {
                let size = random.below(12);
                let mut pair = [0x87000000, 0x80000000];
                if inside {
                    pair.fill_with(|| stream.next().unwrap_or(0));
                }
                let data: Vec<u32> = stream.by_ref().take(4 * size).collect();
                let bytes = 16 * size as u32;
                let refers = random.below(3) == 0;
                let id = if refers { 3 << 28 } else { 1 << 28 };
                b.write_words(at, &[id | size as u32, far, pair[0], pair[1]]);
                b.write_words(if refers { far } else { at + 16 }, &data);
                at += 16;
                *(if refers { &mut far } else { &mut at }) += bytes;
            }
            b.write_words(at, &[7 << 28, 0, 0, 0]);
            // VIF0 has a plain transfer.
            b.write_words(0x20000, &packets(&mut random, 0, 6000, |_| ()).0);
            for quad in b.scratch.as_mut_slice().as_chunks_mut::<16>().0 {
                // Also the tag of three more quadwords.
                let code = [0x10000003, 0, random.command(), random.command()];
                for (dst, w) in quad.as_chunks_mut::<4>().0.iter_mut().zip(code) {
                    *dst = w.to_le_bytes();
                }
            }
            // NOPs, and here and there the end of a program or an M bit.
            // VU1 also kicks packets that signal, and stores into them.
            let kicks = [0, 0, 1, 8][random.below(4)];
            let mut pairs = |code: &mut [u8], kicks| {
                for pair in code.as_chunks_mut::<8>().0 {
                    let end = [2, 2, 1, 1, 1, 0][random.below(200).min(5)] << 61;
                    let lower = match random.below(128) {
                        n if n < kicks => 0x80000efc,     // XGKICK vi01
                        n if n < 2 * kicks => 0x10010808, // IADDIU vi01, vi01, 8
                        // SQ vf01, 0 to 7(vi01)
                        n if n < 3 * kicks => 0x03e10800 + random.below(8) as u64,
                        _ => 0x8000033cu64,
                    };
                    *pair = (0x000002ff_00000000 | lower | end).to_le_bytes();
                }
            };
            pairs(b.vu0.code_mut(), 0);
            pairs(b.vu1.code_mut(), kicks);
            b.vu1.vf[1] = [random.next(), random.next(), 0x62, 0];
            for packet in b.vu1.data.as_chunks_mut::<128>().0 {
                let (words, last) = (random.below(8), random.below(8) != 0);
                let tag = 14u128 << 64 | 1 << 60 | u128::from(last) << 15 | words as u128;
                packet[..16].copy_from_slice(&tag.to_le_bytes());
                for quad in packet[16..].as_chunks_mut::<16>().0 {
                    // SIGNAL, FINISH and LABEL
                    let register = [0x60, 0x61, 0x62, 0x0f][random.below(4)];
                    *quad = (register << 64 | u128::from(random.next())).to_le_bytes();
                }
            }
            b.gs.imr = [0x7f00, 0x7f00, 0x7c00, 0x7d00, 0x7e00][random.below(5)];
            let faults = random.below(3) * 20;
            for _ in 0..faults {
                // VU0 stops at a reserved instruction and can interrupt.
                let at = 8 * random.below(512);
                b.vu0.code_mut()[at..at + 4].copy_from_slice(&0x7e000000u32.to_le_bytes());
            }
            for vif in &mut b.vif {
                // Commands do not interrupt.
                vif.regs[2] = u32::from(random.below(8) == 0);
            }
            b.regs.mask = [0, 0x10, 0x20, 0x20, 0x30, 0x31, 0x60, 0x40, 1, 0x21][random.below(10)];
            let ends = if replaced == 60 { 1 << 24 } else { 2 << 16 };
            b.dmac.reg(0xe000, Some(3)); // The EE can use the bus.
            b.dmac.reg(0xe010, Some([0, ends][random.below(2)]));
            b.dmac.reg(0xe020, Some([1, 2, 0x100][random.below(3)]));
            // SPR_FROM follows this even while VIF1 is not used.
            b.dmac.reg(0x9010, Some(CHAIN));
            b.dmac.reg(0x9030, Some(CHAIN));
            if b.regs.mask & 0x20 != 0 {
                b.dmac.reg(0x9000, Some(0x105 | u32::from(inside) << 6));
            }
            if b.regs.mask & 0x10 != 0 {
                b.dmac.reg(0x8010, Some(0x20000));
                b.dmac.reg(0x8020, Some(1500));
                b.dmac.reg(0x8000, Some(0x101));
            }
            m.run_budget(&mut 15000);
            // The next grant shows a line that nobody has watched.
            for (n, wait) in m.board.regs.irq_wait.iter_mut().enumerate() {
                if u32::from(*wait) >= IRQ_LATENCY {
                    *wait = 0;
                    m.cpu.cop0.regs[13] |= 0x400 << n;
                }
            }
            (snapshot(&mut m), m.cpu.gpr[20])
        };
        let (grouped, count) = run(false);
        let (single, _) = run(true);
        assert!(grouped == single, "round {round}");
        taken += count;
    }
    assert!(taken > 5000, "{taken}");
}

#[test]
fn a_wait_for_vu0_ends_on_its_actual_cycle() {
    // QMFC2.I, CFC2.I, QMTC2.I, CTC2.I and VADD.
    for wait in [0x482a0801, 0x484a8001, 0x48aa0801, 0x48ca0801, 0x4be20868] {
        for compare in 8..=48 {
            let run = |lockstep| {
                let mut m = Machine::new(None, 0).unwrap();
                m.board.lockstep = lockstep;
                // VCALLMS, the wait, MFC0 r10, Count, B and ADDU r11, r11, r10
                let program = [0x4a000038, wait, 0x400a4800, 0x1000fffc, 0x016a5821];
                interruptible(&mut m, &program, &[(26, 5000)]);
                m.cpu.cop0.regs[11] = compare;
                let pairs = m.board.vu0.code_mut().as_chunks_mut::<8>().0;
                for (i, pair) in pairs.iter_mut().enumerate() {
                    let flag = match i {
                        20 => 1 << 61, // M
                        30 => 1 << 62, // E
                        _ => 0,
                    };
                    *pair = (0x000002ff_8000033cu64 | flag).to_le_bytes();
                }
                m.run_budget(&mut 120);
                assert_eq!(m.cpu.gpr[20], 1);
                (m.cpu.pc, m.cpu.gpr, m.board.vu0.pc)
            };
            assert_eq!(run(false), run(true), "{wait:x} with Compare {compare}");
        }
    }
}

#[test]
fn a_loop_sees_what_vu0_stores_on_its_actual_cycle() {
    for length in 1..=40 {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            let program = [
                0x4a000038, // VCALLMS
                0x8d2a0000, // LW r10, 0(r9)
                0x1140fffe, // BEQZ r10, back to it
                0, 0x400a4800, // MFC0 r10, Count
                0x1000ffff, // B to itself
            ];
            interruptible(&mut m, &program, &[(9, 0x11004000)]);
            m.cpu.cop0.regs[11] = 5000;
            m.board.vu0.vi[1] = 5;
            let pairs = m.board.vu0.code_mut().as_chunks_mut::<8>().0;
            pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
            // ISW.xyzw vi1, 0(vi0)
            pairs[length] = 0x000002ff_0be10000u64.to_le_bytes();
            m.run_budget(&mut 200);
            assert!(m.cpu.pc == 0x80001014 || m.cpu.pc == 0x80001018);
            m.cpu.gpr
        };
        assert_eq!(run(false), run(true), "after {length}");
    }
}

#[test]
fn a_wait_ends_when_dma_replaces_the_instruction() {
    let run = |lockstep| {
        let mut m = Machine::new(None, 0).unwrap();
        m.board.lockstep = lockstep;
        // SPR_FROM gets to the QMFC2.I at 0x1100 long after the EE.
        let mut program = [0; 65];
        program[64] = 0x482a0801;
        interruptible(&mut m, &program, &[]);
        m.cpu.cop0.regs[11] = 5000;
        m.cpu.pc = 0x800010f0;
        m.cpu.next_pc = 0x800010f4;
        let b = &mut m.board;
        b.vu0.start(0); // This program has no end.
        b.dmac.reg(0xe000, Some(3)); // The EE can use the bus.
        b.dmac.reg(0xd010, Some(0x1000));
        b.dmac.reg(0xd020, Some(32));
        b.dmac.reg(0xd000, Some(0x100));
        m.run_budget(&mut 200);
        assert!(m.board.vu0.running);
        (m.cpu.pc, snapshot(&mut m))
    };
    let (grouped, single) = (run(false), run(true));
    assert_eq!(grouped.0, single.0);
    assert!(grouped.0 > 0x80001100 && grouped.1 == single.1);
}

#[test]
fn a_held_launch_interrupts_without_any_dma() {
    for (unit, length) in [(0, 3), (0, 40), (0, 300), (1, 3), (1, 40), (1, 300)] {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            interruptible(&mut m, &COUNT, &[(26, 5000)]);
            m.cpu.cop0.regs[11] = 5000;
            let b = &mut m.board;
            let end = |code: &mut [u8]| {
                for (i, pair) in code.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    let end = u64::from(i == length) << 62;
                    *pair = (0x000002ff_8000033c | end).to_le_bytes();
                }
            };
            end(b.vu0.code_mut());
            end(b.vu1.code_mut());
            if unit == 0 {
                b.vu0.start(0);
            } else {
                b.vu1.start(0);
            }
            b.regs.mask = 0x10 << unit;
            b.vif_word(unit, 0x94000000); // MSCAL
            assert!(b.vif[unit].launching());
            m.run_budget(&mut 1000);
            assert_eq!(m.cpu.gpr[20], 1);
            snapshot(&mut m)
        };
        assert!(run(false) == run(true), "VIF{unit}, {length} pairs");
    }
}

#[test]
fn each_interrupt_line_has_its_own_delay() {
    // SPR_FROM and a command for VIF1 interrupt within a few cycles. The
    // INTC_MASK load leaves the burst between them.
    let program = [0x25080001, 0x01685821, 0x8eeaf010, 0x1000fffc, 0];
    for enabled in [0x70010c01, 0x70010401, 0x70010801] {
        for (quads, credit) in (1..=12).flat_map(|n| [(n, 0), (n, 1)]) {
            let run = |lockstep| {
                let mut m = Machine::new(None, 0).unwrap();
                m.board.lockstep = lockstep;
                m.credit = credit;
                interruptible(&mut m, &program, &[]);
                m.cpu.cop0.regs[11] = 5000;
                m.cpu.cop0.regs[12] = enabled;
                let b = &mut m.board;
                b.write_words(0x2000 + 16 * quads - 4, &[0x80000000]);
                b.regs.mask = 0x20;
                b.dmac.reg(0xe000, Some(3)); // The EE can use the bus.
                b.dmac.reg(0xe010, Some(1 << 24));
                b.dmac.reg(0x9010, Some(0x2000));
                b.dmac.reg(0x9020, Some(quads));
                b.dmac.reg(0x9000, Some(0x101));
                b.dmac.reg(0xd010, Some(0x4000));
                b.dmac.reg(0xd020, Some(6));
                b.dmac.reg(0xd000, Some(0x100));
                m.run_budget(&mut 80);
                assert_ne!(m.cpu.gpr[20], 0);
                (m.cpu.gpr, snapshot(&mut m))
            };
            let (grouped, single) = (run(false), run(true));
            assert_eq!(grouped.0, single.0, "{enabled:x}, {quads}, {credit}");
            assert!(grouped.1 == single.1, "{enabled:x}, {quads}, {credit}");
        }
    }
}

#[test]
fn cause_shows_a_request_on_its_actual_cycle() {
    for (at, credit) in (0..24).flat_map(|n| [(n, 0), (n, 1)]) {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            m.credit = credit;
            // MFC0 r10, Cause and ADDU r11, r11, r10 behind a store that
            // starts VIF1. Interrupts stay disabled.
            let mut program = [0x400a6800, 0x016a5821].repeat(40);
            program.splice(..0, std::iter::repeat_n(0, at));
            program[at / 2] = 0xaee89000; // SW r8, D1_CHCR
            interruptible(&mut m, &program, &[(8, 0x101)]);
            m.cpu.cop0.regs[11] = 5000;
            m.cpu.cop0.regs[12] = 0x70010c00;
            let b = &mut m.board;
            b.write_words(0x200c, &[0x80000000]);
            b.regs.mask = 0x20;
            b.dmac.reg(0xe000, Some(1));
            b.dmac.reg(0xe010, Some(2 << 16));
            b.dmac.reg(0x9010, Some(0x2000));
            b.dmac.reg(0x9020, Some(3));
            m.run_budget(&mut 60);
            assert_ne!(m.cpu.gpr[11] as u32, 0);
            (m.cpu.pc, m.cpu.gpr)
        };
        assert_eq!(run(false), run(true), "{at}, {credit}");
    }
}

#[test]
fn an_acknowledged_request_does_not_shorten_the_next_delay() {
    use cpu_r5900::EeBus;
    // VIF1 interrupts in the first bus grant and timer 0 after 16 cycles.
    // The EE acknowledges the former before it reaches the core.
    let run = |mask, at: usize| {
        let mut m = Machine::new(None, 0).unwrap();
        let mut program = [0; 40];
        program[at] = 0xaee8f000; // SW r8, INTC_STAT
        program[38] = 0x1000ffff; // B to itself
        interruptible(&mut m, &program, &[(8, 0x20)]);
        m.cpu.cop0.regs[11] = 5000;
        let b = &mut m.board;
        b.write_words(0x200c, &[0x80000000]);
        b.regs.mask = mask;
        assert!(b.store(0x10000020, 4, 8));
        assert!(b.store(0x10000010, 4, 0x180));
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x2000));
        b.dmac.reg(0x9020, Some(1));
        b.dmac.reg(0x9000, Some(0x101));
        m.run_budget(&mut 60);
        assert_eq!(m.cpu.gpr[20], 1);
        m.cpu.gpr[19]
    };
    for at in 3..9 {
        assert_eq!(run(0x220, at), run(0x200, at), "{at}");
    }
}

#[test]
fn an_error_of_vu0_interrupts_on_its_actual_cycle() {
    for (length, credit) in (0..20).flat_map(|n| [(n, 0), (n, 1)]) {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            m.credit = credit;
            // VCALLMS, and a counter with a QMFC2 that needs VU0's clock
            let program = [
                0x4a000038, 0x25080001, 0x482a0800, 0x01685821, 0x1000fffc, 0,
            ];
            interruptible(&mut m, &program, &[]);
            m.cpu.cop0.regs[11] = 5000;
            m.board.regs.mask = 0x40;
            let pairs = m.board.vu0.code_mut().as_chunks_mut::<8>().0;
            pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
            pairs[length][..4].copy_from_slice(&0x7e000000u32.to_le_bytes());
            m.run_budget(&mut 60);
            assert_eq!(m.cpu.gpr[20], 1);
            m.cpu.gpr
        };
        assert_eq!(run(false), run(true), "after {length}, {credit}");
    }
}

#[test]
fn bc0_sees_a_finished_channel_on_its_actual_cycle() {
    for (quads, credit) in (1..=12).flat_map(|n| [(n, 0), (n, 1)]) {
        let run = |lockstep| {
            let mut m = Machine::new(None, 0).unwrap();
            m.board.lockstep = lockstep;
            m.credit = credit;
            // BC0TL and ADDIU r8, r8, 1, which waits for the condition
            let program = [0x41030001, 0x25080001].repeat(30);
            interruptible(&mut m, &program, &[]);
            m.cpu.cop0.regs[11] = 5000;
            let b = &mut m.board;
            b.dmac.reg(0xe000, Some(3)); // The EE can use the bus.
            b.dmac.reg(0xe020, Some(0x100));
            b.dmac.reg(0xd010, Some(0x4000));
            b.dmac.reg(0xd020, Some(quads));
            b.dmac.reg(0xd000, Some(0x100));
            m.run_budget(&mut 40);
            assert!((1..30).contains(&(m.cpu.gpr[8] as u32)));
            (m.cpu.pc, m.cpu.gpr)
        };
        assert_eq!(run(false), run(true), "{quads}, {credit}");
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
    b.vu1.code_mut()[768 * 8 + 7] = 0x40;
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
    // VIF1 can select scratchpad, but fromSPR only addresses the main bus.
    assert_eq!(cpu.gpr[5] as u64, 0x2220);
    assert_eq!(b.dmac.reg(0xd010, None), 0x2220);
    assert_eq!(b.dmac.reg(0x9030, None), 0x80001230);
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
                    assert!(b.deadline(1024, phase) >= ticks);
                    assert!(!b.local_store(0xb0, 16));
                    assert_eq!(b.burst_word(0x10009010, 2), None);
                    b.advance(ticks, false, phase);
                }
                assert_eq!(b.dmac.reg(0x9020, None), 4);
                b.gs.reg(0x50, 1 << 16);
                b.gs.reg(0x53, 1);
                for i in 0..8u64 {
                    let lo = 0x1000 + 2 * i;
                    assert_eq!(b.gs.download(), lo | (lo + 1) << 32);
                }
                let mut state = [0; 512];
                let mut out = Stream::Write(&mut state);
                b.vif[1].state(&mut out).unwrap();
                b.gif.state(&mut b.gs, &mut out).unwrap();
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
            assert!(b.deadline(1024, 0) >= 4);
            b.advance(4, false, 0);
            assert_eq!(b.gs.csr, csr);
            assert_eq!(b.gs.siglbl, 0);
            b.deadline(1024, 4);
            b.advance(2, false, 0);
            match id {
                0x60 => assert_eq!(b.gs.siglbl, 0xabcd),
                0x61 => assert_ne!(b.gs.csr & 2, 0),
                _ => assert_eq!(b.gs.siglbl, 0xabcd << 32),
            }
        }
    }
}

// Serialize a whole machine for exact comparisons.
#[cfg(test)]
pub(super) fn snapshot(m: &mut Machine) -> Vec<u8> {
    use emu_common::state::{State, Stream};
    let mut buf = vec![0u8; 64 << 20];
    let total = buf.len();
    let mut s = Stream::Write(&mut buf);
    m.state(&mut s).unwrap();
    let used = total - s.remaining();
    buf.truncate(used);
    buf
}

/// Clock the devices for `ticks` cycles in EE windows, then again one bus
/// grant at a time. Both must leave the same machine. Return the number
/// of windows the grouped run used.
#[cfg(test)]
fn windows_match_lockstep(setup: impl Fn(&mut Machine), ticks: u32, credit: u32) -> u32 {
    let run = |lockstep: bool| {
        let mut m = Machine::new(None, 0).unwrap();
        m.board.lockstep = lockstep;
        setup(&mut m);
        let (mut left, mut credit, mut windows) = (ticks, credit, 0);
        while left > 0 {
            let n = m.board.deadline(left, credit);
            m.board.advance(n, false, credit & 1);
            left -= n;
            credit = (credit + n) % 8;
            windows += 1;
        }
        (snapshot(&mut m), windows)
    };
    let (grouped, windows) = run(false);
    let (single, _) = run(true);
    assert!(grouped == single, "grouped windows changed the result");
    windows
}

#[test]
fn vif_waits_match_single_grants_through_dma_and_microprogram_events() {
    let wait = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9000, Some(257));
        b.vu1.start(0);
        b.vif_word(1, 0x10000000); // FLUSHE
    };
    // The zero pairs access only VU-local data. The VIF channel cannot
    // finish the pending transfer until its microprogram stops.
    let mut m = Machine::new(None, 0).unwrap();
    wait(&mut m);
    for credit in 0..8 {
        assert!(m.board.deadline(1024, credit) > 8);
    }
    assert!(windows_match_lockstep(wait, 64, 0) < 8);
    // A SIF0 tag arrives with its data, so the window ends at that grant.
    let sif0 = |m: &mut Machine| {
        wait(m);
        m.board.dmac.reg(0xc000, Some(0x104));
        assert!(m.board.iop.sif.to_ee.push(0));
    };
    let mut m = Machine::new(None, 0).unwrap();
    sif0(&mut m);
    assert_eq!(m.board.deadline(1024, 0), 2);
    windows_match_lockstep(sif0, 64, 0);
    // Immediate completion, PATH3 under MSKPATH3 with room or a full
    // FIFO, a pending XGKICK, and a microprogram that ends.
    let cases: [&dyn Fn(&mut Machine); 5] = [
        &|m| {
            m.board.dmac.reg(0xc000, Some(256));
        },
        &|m| {
            m.board.dmac.reg(0xa000, Some(257));
            m.board.gif.mask = true;
        },
        &|m| {
            m.board.dmac.reg(0xa000, Some(257));
            m.board.gif.mask = true;
            for _ in 0..16 {
                assert!(m.board.gif.enqueue(0));
            }
        },
        &|m| m.board.kick = Some(10),
        &|m| m.board.vu1.code_mut()[4 * 8 + 7] = 0x40, // E
    ];
    for (i, case) in cases.iter().enumerate() {
        for credit in [0, 1, 5] {
            windows_match_lockstep(
                |m| {
                    wait(m);
                    case(m);
                },
                64,
                credit,
            );
        }
        if i == 4 {
            let mut m = Machine::new(None, 0).unwrap();
            wait(&mut m);
            case(&mut m);
            let b = &mut m.board;
            let mut credit = 0;
            for _ in 0..4 {
                let n = b.deadline(16 - credit.min(16), credit % 8);
                b.advance(n, false, credit & 1);
                credit += n;
            }
            assert!(!b.vu1.running);
            assert_eq!(b.dmac.reg(0x9000, None), 1);
        }
    }
}

#[test]
fn a_vif_wait_delivers_blank_edges_within_a_window() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9000, Some(257));
        b.vu1.start(0);
        b.vif_word(1, 0x10000000); // FLUSHE
        assert!(b.store(0x12001010, 8, 0xfb00)); // unmask HSINT
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    assert!(b.deadline(1024, 0) > 5);
    // A plain burst can stop early. Run only the issued cycles and
    // still deliver horizontal blank to the GS interrupt controller.
    b.advance(5, true, 0);
    assert_ne!(b.regs.stat & 1, 0);
    assert!(b.vu1.running);
    assert_eq!(b.dmac.reg(0x9000, None), 257);
    let mut single = Machine::new(None, 0).unwrap();
    single.board.lockstep = true;
    setup(&mut single);
    let mut credit = 0;
    while credit < 5 {
        let n = single.board.deadline(5 - credit, credit);
        single.board.advance(n, credit + n == 5, credit & 1);
        credit += n;
    }
    assert!(snapshot(&mut m) == snapshot(&mut single));
}

#[test]
fn path3_image_stream_preserves_fifo_order_and_ee_observation_points() {
    use cpu_r5900::EeBus;

    // Both FIFO extremes occur during an upload. The word at the
    // front must reach the GS before DMA reuses its storage.
    for depth in [1, 16] {
        let setup = |m: &mut Machine| {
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
        };
        let mut m = Machine::new(None, 0).unwrap();
        setup(&mut m);
        let b = &mut m.board;
        let status = b.gif.status();
        let n = b.deadline(1024, 0);
        assert!(n >= 8);
        // The EE must not change a quadword before DMA reads it, nor read
        // a DMA register after the first grant of its window.
        assert!(b.local_ram(0x70, 16));
        assert!(!b.local_store(0x80, 16));
        assert!(!b.local_store(0xbc, 4));
        assert!(b.local_ram(0x80, 16));
        assert_eq!(b.burst_word(0x1000a010, 0), Some(0x80));
        assert_eq!(b.burst_word(0x1000a010, 2), None);
        assert_eq!(b.poll_word(0x1000a020), None);
        b.advance(8, false, 0);
        assert_eq!(b.dmac.reg(0xa010, None), 0xc0);
        assert_eq!(b.dmac.reg(0xa020, None), 4);
        assert_eq!(b.gif.status(), status);
        for _ in 0..depth {
            b.gif.drain_one(&mut b.gs);
        }
        b.gs.reg(0x50, 2 << 16);
        b.gs.reg(0x53, 1);
        for i in 0..2 * (depth as u64 + 4) {
            assert_eq!(b.gs.download(), i);
        }
        windows_match_lockstep(setup, 32, 0);
    }
}

#[test]
fn long_image_streams_match_single_grants_across_memory_wraps() {
    // Image data, a tag that moves the rectangle, and more image data.
    let quads = |loops: u32| {
        let pixels =
            |i: u32| u128::from(i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
        let mut quads: Vec<u128> = (0..loops).map(pixels).collect();
        quads.extend([14 << 64 | 1 << 60 | 2, 5 << 32 | 0x51 << 64, 0x53 << 64]);
        quads.push(2 << 58 | 0x8000 | 50);
        quads.extend((loops..loops + 50).map(pixels));
        quads
    };
    for path in [2, 3] {
        // Both sources wrap 20 quadwords after their start.
        for start in [0x1fffec0u32, 0x80003ec0] {
            for (depth, loops, imr) in [(1, 90, 0), (5, 24, 0x7f00), (16, 37, 0), (11, 9, 0x7f00)] {
                let windows = windows_match_lockstep(
                    |m| {
                        let b = &mut m.board;
                        b.gs.imr = imr;
                        b.gs.reg(0x50, (2 << 16 | 1 << 24) << 32);
                        b.gs.reg(0x52, 117 | 64 << 32);
                        b.gs.reg(0x53, 0);
                        b.gif.push(&mut b.gs, path, 2 << 58 | u128::from(loops));
                        let quads = quads(loops);
                        let (queued, rest) = quads.split_at(if path == 3 { depth } else { 0 });
                        for &quad in queued {
                            assert!(b.gif.enqueue(quad));
                        }
                        for (i, quad) in rest.iter().enumerate() {
                            let at = start as usize + 16 * i;
                            let memory = if start >> 31 != 0 {
                                &mut b.scratch.as_mut_slice()[at & 0x3ff0..]
                            } else {
                                &mut b.ram.as_mut_slice()[at & 0x1fffff0..]
                            };
                            memory[..16].copy_from_slice(&quad.to_le_bytes());
                        }
                        let count = rest.len() as u32;
                        b.dmac.reg(0xe000, Some(1));
                        let channel = if path == 3 {
                            0xa000
                        } else {
                            b.vif_word(1, 0x50000000 | count);
                            0x9000
                        };
                        b.dmac.reg(channel + 0x10, Some(start));
                        b.dmac.reg(channel + 0x20, Some(count));
                        b.dmac.reg(channel, Some(257));
                    },
                    400,
                    depth as u32 % 8,
                );
                assert!(windows < 40, "path {path} took {windows} windows");
            }
        }
    }
}

#[test]
fn a_waiting_direct_packet_enters_where_an_image_packet_ends() {
    // PATH3 sends an image and then writes the register that PATH2 waits to
    // write, so its final value shows which packet came first.
    let write = |value: u128| [14 << 64 | 1 << 60 | 0x8000 | 1, 0x4a << 64 | value];
    for depth in [1usize, 7, 16] {
        windows_match_lockstep(
            |m| {
                let b = &mut m.board;
                b.dmac.reg(0xe000, Some(1));
                b.gs.reg(0x50, (2 << 16 | 1 << 24) << 32);
                b.gs.reg(0x52, 64 | 64 << 32);
                b.gs.reg(0x53, 0);
                b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8000 | 60);
                let mut quads: Vec<u128> = (1..=60).collect();
                quads.extend(write(1));
                let (queued, rest) = quads.split_at(depth);
                for &quad in queued {
                    assert!(b.gif.enqueue(quad));
                }
                for (at, quads) in [(0x4000, rest), (0x8000, &write(0)[..])] {
                    let memory = b.ram.as_mut_slice()[at..].as_chunks_mut::<16>().0;
                    for (to, quad) in memory.iter_mut().zip(quads) {
                        *to = quad.to_le_bytes();
                    }
                }
                b.vif_word(1, 0x50000002);
                for (channel, at, count) in [(0xa000, 0x4000, rest.len()), (0x9000, 0x8000, 2)] {
                    b.dmac.reg(channel + 0x10, Some(at));
                    b.dmac.reg(channel + 0x20, Some(count as u32));
                    b.dmac.reg(channel, Some(257));
                }
            },
            200,
            depth as u32 % 8,
        );
    }
}

#[test]
fn intermittent_path3_only_yields_to_regular_direct_from_the_ee_fifo() {
    use cpu_r5900::EeBus;

    for high in [false, true] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.gif.mode = 4;
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8010));
        for _ in 0..16 {
            assert!(b.gif.enqueue(0));
        }
        let command = if high { 0x51000001u128 } else { 0x50000001 };
        assert!(b.store(0x10005000, 16, command << 96));
        assert!(b.store(0x10005000, 16, 0x8000));
        assert!(b.vif[1].pending());
        b.advance(16, false, 0);
        assert_eq!(b.vif[1].pending(), high);
        assert_eq!(b.gif.status() & 32 != 0, !high);
        b.advance(16, false, 0);
        assert!(!b.vif[1].pending());
        assert_eq!(b.gif.queued(), 0);
        assert!(b.gif.ready(1));
    }
}

#[test]
fn intermittent_image_releases_direct_dma_on_the_eighth_grant() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.gif.mode = 4;
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8020));
        assert!(b.gif.enqueue(0));
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0xa020, Some(31));
        b.dmac.reg(0xa000, Some(257));
        b.vif_word(1, 0x50000001);
        assert!(b.store(0x800, 16, 0x8000));
        b.dmac.reg(0x9010, Some(0x800));
        b.dmac.reg(0x9020, Some(1));
        b.dmac.reg(0x9000, Some(257));
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    b.advance(16, false, 0);
    assert_eq!(b.dmac.reg(0x9020, None), 0);
    assert_eq!(b.gif.paused_image(), (24, 0x8020));
    assert_ne!(b.gif.status() & 32, 0);
    windows_match_lockstep(setup, 16, 0);
    windows_match_lockstep(setup, 64, 0);
}

#[test]
fn intermittent_path3_admits_a_pending_kick_between_dma_grants() {
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.gif.mode = 4;
        b.kick = Some(0);
        b.vu1.data[..16].copy_from_slice(&(14u128 << 64 | 1 << 60 | 0x8001).to_le_bytes());
        b.vu1.data[16..32].copy_from_slice(&(0x61u128 << 64).to_le_bytes());
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8020));
        assert!(b.gif.enqueue(0));
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0xa020, Some(31));
        b.dmac.reg(0xa000, Some(257));
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    b.advance(16, false, 0);
    assert_eq!(b.kick, Some(0));
    assert_eq!(b.gs.csr & 2, 0);
    b.advance(1, false, 0);
    assert_eq!(b.kick, Some(1));
    assert_eq!(b.gif.paused_image(), (24, 0x8020));
    b.advance(1, false, 1);
    assert_eq!(b.kick, None);
    assert_ne!(b.gs.csr & 2, 0);
    for ticks in [17, 18, 64] {
        windows_match_lockstep(setup, ticks, 0);
    }
}

#[test]
fn path3_image_grants_match_single_grants_beside_other_channels() {
    let base = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0xa020, Some(8));
        b.dmac.reg(0xa000, Some(0x105));
    };
    for tag in [
        0xe << 64 | 1 << 60 | 8, // packed A+D
        2 << 58 | 4,             // last four image words
        2 << 58 | 5,
    ] {
        windows_match_lockstep(
            |m| {
                base(m);
                let b = &mut m.board;
                b.gif.push(&mut b.gs, 3, tag);
                b.gif.enqueue(0);
            },
            48,
            0,
        );
    }
    let cases: [&dyn Fn(&mut Machine); 4] = [
        &|m| {
            m.board.dmac.reg(0xe000, Some(13));
        }, // MFIFO
        &|m| {
            m.board.dmac.reg(0xa000, Some(0x109));
        }, // interleave
        &|m| {
            m.board.dmac.reg(0xa000, Some(0x101));
            m.board.dmac.reg(0x9000, Some(0x101));
            m.board.vif_word(1, 0x14000000);
            m.board.dmac.reg(0xc000, Some(0x104));
            m.board.vu1.code_mut()[3 * 8 + 7] = 0x40; // E
        },
        &|m| {
            m.board.dmac.reg(0xc000, Some(0x104));
            assert!(m.board.iop.sif.to_ee.push(0));
        },
    ];
    for case in cases {
        for credit in [0, 3] {
            windows_match_lockstep(
                |m| {
                    base(m);
                    case(m);
                },
                48,
                credit,
            );
        }
    }
}

#[test]
fn merge_transfers_retire_in_quiet_bursts_at_any_clock_phase() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for credit in 0..8 {
        for prefix in [0, 6, 7, 184] {
            let mut cpu = Cpu::new(0);
            cpu.gpr[1] = 1024;
            b.ram.as_mut_slice()[..1024].fill(0);
            assert!(b.store(1024, 4, 0x12345678));
            assert!(b.store(prefix * 4, 4, 0x88220003)); // LWL
            let limit = b.deadline(296, credit);
            assert_eq!(limit, 296);
            assert_eq!(cpu.run_plain_until_scalar(b, limit), 296);
            assert_eq!(cpu.gpr[2], 0x12345678);
        }
    }
}

#[test]
fn vif_payload_grants_guard_ee_observations_and_reach_completion() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x80));
        b.dmac.reg(0x9020, Some(8));
        b.dmac.reg(0x9000, Some(257));
        b.vif_word(1, 0xec050000); // V4-32 with interrupt
        for i in 0..5 {
            assert!(b.store(0x80 + 16 * i, 16, u128::from(i + 1)));
        }
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    assert!(b.deadline(1024, 1) >= 7);
    assert!(b.local_store(0x70, 16));
    assert!(!b.local_store(0x80, 16));
    assert!(!b.local_store(0xbc, 4));
    assert_eq!(b.burst_word(0x10009010, 1), None);
    assert_eq!(b.poll_word(0x10009020), None);
    assert_eq!(b.plain(0x11008000), None);
    assert_eq!(b.plain(0x1100c000), None);
    b.advance(3, false, 1); // EE stopped early, after two grants
    assert_eq!(b.dmac.reg(0x9010, None), 0xa0);
    assert_eq!(b.dmac.reg(0x9020, None), 6);
    assert_eq!(b.vu1.quad(0), 1);
    assert_eq!(b.vu1.quad(1), 2);
    let mut credit = 4;
    for _ in 0..4 {
        let n = b.deadline(1024, credit);
        b.advance(n.min(16), false, credit & 1);
        credit = (credit + n.min(16)) % 8;
    }
    assert_eq!(b.vu1.quad(4), 5);
    assert!(b.vif[1].irq);
    assert_ne!(b.regs.stat & 32, 0);
    // Variations that end or stall the transfer early.
    let cases: [&dyn Fn(&mut Machine); 5] = [
        &|_| (),
        &|m| m.board.vif[1].regs[4] = 0x0201, // STCYCL fill
        &|m| m.board.kick = Some(0),
        &|m| {
            m.board.dmac.reg(0xc000, Some(256));
        },
        &|m| {
            m.board.dmac.reg(0x9000, Some(0x109));
        }, // interleave
    ];
    for case in cases {
        for credit in [0, 1, 6] {
            windows_match_lockstep(
                |m| {
                    setup(m);
                    case(m);
                },
                24,
                credit,
            );
        }
    }
}

#[test]
fn aligned_unpack_ends_before_interrupting_mark_in_the_next_grant() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x80));
        b.dmac.reg(0x9020, Some(5));
        b.dmac.reg(0x9000, Some(257));
        b.vif_word(1, 0x6c04_03ff); // V4-32, crossing the data memory wrap
        for i in 0..4 {
            assert!(b.store(0x80 + 16 * i, 16, u128::from(i + 1)));
        }
        assert!(b.store(0xc0, 16, 0x8700_1234));
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    b.advance(8, false, 0);
    assert_eq!(b.vu1.quad(1023), 1);
    assert_eq!(b.vu1.quad(2), 4);
    assert_eq!(b.vif[1].regs[6], 0);
    assert_eq!(b.dmac.reg(0x9020, None), 1);
    assert_eq!(b.regs.stat & 32, 0);
    b.advance(2, false, 0);
    assert_eq!(b.vif[1].regs[3], 0x1234);
    assert_ne!(b.regs.stat & 32, 0);
    for credit in [0, 1] {
        for ticks in 7..=11 {
            windows_match_lockstep(setup, ticks, credit);
        }
    }
}

#[test]
fn vif_mfifo_grants_preserve_the_producer_and_tag_address() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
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
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    b.deadline(1024, 0);
    assert_eq!(b.poll_word(0x10009030), None);
    b.advance(6, false, 0);
    b.deadline(1024, 0);
    assert_eq!(b.burst_word(0x10009030, 0), Some(0x1b0));
    windows_match_lockstep(setup, 32, 0);
    // Stop before the wrap, a reference tag, and a tag at the producer.
    let cases: [&dyn Fn(&mut Machine); 3] = [
        &|m| {
            m.board.dmac.reg(0xd010, Some(0x130));
            m.board.dmac.reg(0x9010, Some(0x1d0));
        },
        &|m| {
            m.board.dmac.reg(0x9000, Some(0x30000105));
        },
        &|m| {
            m.board.dmac.reg(0x9000, Some(0x30000105));
            m.board.dmac.reg(0xd010, Some(0x140));
        },
    ];
    for case in cases {
        windows_match_lockstep(
            |m| {
                setup(m);
                case(m);
            },
            32,
            0,
        );
    }
}

#[test]
fn path1_reads_see_vif_uploads_on_their_actual_bus_cycle() {
    use cpu_r5900::EeBus;
    use emu_common::state::Stream;
    let run = |phase: u32, dest: u32, single: bool| {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.lockstep = single;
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
        let mut done = 0;
        while done < n {
            let w = b.deadline(n - done, phase + done);
            b.advance(w, false, (phase + done) & 1);
            done += w;
        }
        assert_eq!(b.kick, Some(n as u16));
        assert_eq!(b.dmac.reg(0x9020, None), 4);
        assert_eq!(b.vu1.quad(dest as u16 + 3), 4 << 64);
        let mut state = [0; 128];
        let mut out = Stream::Write(&mut state);
        b.gif.state(&mut b.gs, &mut out).unwrap();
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
fn path1_packets_match_single_grants_through_registers_and_eop() {
    for (mode, reg, count) in [(0, 2, 9), (0, 2, 8), (0, 14, 9), (1, 1, 17), (1, 1, 16)] {
        windows_match_lockstep(
            |m| {
                let b = &mut m.board;
                b.dmac.reg(0xe000, Some(1));
                b.dmac.reg(0x9000, Some(257));
                b.kick = Some(0);
                b.vif_word(1, 0x11000000); // FLUSH
                let tag =
                    (reg as u128) << 64 | 1 << 60 | (mode as u128) << 58 | 0x8000 | count as u128;
                assert!(!b.gif.push(&mut b.gs, 1, tag));
            },
            40,
            0,
        );
    }
}

/// VU1 goes on after an XGKICK and can replace the packet under PATH1, which
/// takes one quadword per cycle, before VU1 writes in that cycle.
#[test]
fn path1_sends_each_quadword_as_it_is_on_its_cycle() {
    // Quadword `i` of the packet sets four bits of LABEL.
    let label = |i: u32, value: u32| {
        let lanes = [value << (4 * i), 0xf << (4 * i), 0x62, 0];
        lanes.map(u32::to_le_bytes)
    };
    let sent = |delay: usize, replaced: u32, lockstep: bool| {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.lockstep = lockstep;
        let quads = b.vu1.data.as_chunks_mut::<16>().0;
        quads[0] = (14u128 << 64 | 1 << 60 | 0x8008).to_le_bytes();
        for (i, quad) in (0..8).zip(&mut quads[1..]) {
            quad.copy_from_slice(label(i, 1).as_flattened());
        }
        b.vu1.vf[1] = label(replaced, 2).map(u32::from_le_bytes);
        let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
        pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
        pairs[0] = 0x000002ff_800006fcu64.to_le_bytes(); // XGKICK vi0
        let store = 0x000002ff_03e00801u64 + u64::from(replaced); // SQ vf1, 1 + replaced(vi0)
        pairs[delay] = store.to_le_bytes();
        pairs[30] = 0x400002ff_8000033cu64.to_le_bytes(); // E
        b.vu1.start(0);
        let mut left = 40;
        while left > 0 {
            let n = b.deadline(left, 0);
            b.advance(n, false, 0);
            left -= n;
        }
        assert!(b.kick.is_none() && !b.vu1_running());
        (b.gs.siglbl >> 32) as u32
    };
    for delay in 1..=12 {
        for replaced in 0..8 {
            // The packet leaves on cycles 1 to 9, with its tag first.
            let value = if delay < replaced as usize + 2 { 2 } else { 1 };
            let expected = 0x1111_1111 + ((value - 1) << (4 * replaced));
            for lockstep in [true, false] {
                let label = sent(delay, replaced, lockstep);
                assert_eq!(label, expected, "{replaced} after {delay}, {lockstep}");
            }
        }
    }
}

#[test]
fn path3_grants_with_live_packed_addresses_match_single_grants() {
    let packed = 14u128 << 64 | 1 << 60 | 0x8009;
    for (tag, addresses) in [
        (packed, [1u8, 2, 3, 4]),
        (packed, [1, 2, 3, 0x61]),
        (1 << 58 | 1 << 60 | 8, [0; 4]), // final REGLIST word
        (1 << 58 | 1 << 60 | 9, [0; 4]),
    ] {
        windows_match_lockstep(
            |m| {
                let b = &mut m.board;
                b.dmac.reg(0xe000, Some(1));
                b.dmac.reg(0xa020, Some(8));
                b.dmac.reg(0xa000, Some(0x101));
                assert!(!b.gif.push(&mut b.gs, 3, tag));
                for id in addresses {
                    assert!(b.gif.enqueue(u128::from(id) << 64));
                }
            },
            40,
            0,
        );
    }
}

#[test]
fn long_dma_windows_protect_source_and_stop_at_the_last_word() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x400));
        b.dmac.reg(0x9020, Some(65));
        b.dmac.reg(0x9000, Some(257));
        b.vif_word(1, 0xec410000);
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    assert!(b.deadline(512, 0) >= 128);
    assert!(b.local_store(0x3f0, 16));
    assert!(!b.local_store(0x400, 16));
    assert!(!b.local_store(0x7f0, 16));
    assert!(b.local_ram(0x7f0, 16));
    b.advance(128, false, 0);
    assert!(!b.vif[1].irq);
    assert_eq!(b.dmac.reg(0x9020, None), 1);
    b.deadline(512, 0);
    b.advance(2, false, 0);
    assert!(b.vif[1].irq);
    windows_match_lockstep(setup, 160, 0);
}

#[test]
fn concurrent_unpack_respects_wrapped_vu_reads_and_the_bus_phase() {
    // Zero pairs conservatively access QW0. A wrapped upload includes it.
    for addr in [0, 1022, 512] {
        for credit in [0, 1] {
            windows_match_lockstep(
                |m| {
                    let b = &mut m.board;
                    b.dmac.reg(0xe000, Some(1));
                    b.dmac.reg(0x9010, Some(0x400));
                    b.dmac.reg(0x9020, Some(12));
                    b.dmac.reg(0x9000, Some(257));
                    b.vif_word(1, 0x6c0c0000 | addr);
                    b.ram.as_mut_slice()[0x400..0x500].fill(0x5a);
                    b.vu1.start(0);
                },
                32,
                credit,
            );
        }
    }
}

#[test]
fn validated_wait_follows_live_branches_and_stops_at_the_event() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.dmac.reg(0xe000, Some(1));
    b.dmac.reg(0x9000, Some(257));
    b.vu1.start(0);
    b.vif_word(1, 0x10000000); // FLUSHE
    // Branch over the first E (at 2), executing a delay slot at 1.
    b.vu1.code_mut()[..4].copy_from_slice(&0x40000003u32.to_le_bytes());
    b.vu1.code_mut()[2 * 8 + 7] = 0x40;
    b.vu1.code_mut()[202 * 8 + 7] = 0x40;
    // The EE polls D1_CHCR. The wait ends on the grant that clears STR.
    let limit = b.grant_deadline(512, 0, 0);
    assert_eq!(limit, 512);
    let n = b.wait_devices(limit, 0, &[(0x10009000, 257)]);
    assert!((200..=210).contains(&n), "{n}");
    assert!(!b.vu1.running);
    assert_eq!(b.dmac.reg(0x9000, None), 1);
    b.advance(n, false, 0);
    assert!(!b.vu1.running);
}

#[test]
fn path1_yield_preserves_in_flight_vif1_uploads() {
    use cpu_r5900::EeBus;
    let run = |single: bool, start: u16| {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.lockstep = single;
        // PATH1 needs row zero before the speculative store. The first
        // eight VU cycles never touch the VIF destination, but a lead
        // taken after the conflict can run past the end of that window.
        assert!(!b.gif.push(&mut b.gs, 1, 2u128 << 64 | 1 << 60 | 0x8010));
        b.kick = Some(start);
        let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
        pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
        pairs[2] = 0x000002ff_03e00800u64.to_le_bytes(); // SQ vf1, 0(vi0)
        pairs[8] = 0x000002ff_01e20040u64.to_le_bytes(); // LQ vf2, 64(vi0)
        b.vu1.start(0);
        assert!(b.store(0x80, 16, 42));
        b.vif_word(1, 0x6c100040); // V4-32, row 64
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x9010, Some(0x80));
        b.dmac.reg(0x9020, Some(8));
        b.dmac.reg(0x9000, Some(257));
        for cycles in [8, 6] {
            b.horizon = cycles;
            b.deadline(cycles, 0);
            b.advance(cycles, false, 0);
        }
        b.sync_vu1();
        assert_eq!(b.vu1.quad(64), 42);
        b.vu1.vf[2][0]
    };
    // Starting at the last row forces a read before the conflict.
    // The second read can no longer take data from the initial mark.
    for start in [0, 1023] {
        assert_eq!(run(true, start), 42);
        assert_eq!(run(false, start), 42);
    }
}

// The scratchpad channel can write the memory that VIF1 is about to read.
// A neighbouring transfer must leave the window open.
#[test]
fn dma_cannot_follow_a_tag_another_channel_can_replace() {
    use cpu_r5900::EeBus;
    for (dest, grants) in [(0x100, 0), (0x110, 1)] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xd010, Some(dest));
        b.dmac.reg(0xd020, Some(1));
        b.dmac.reg(0xd000, Some(0x100));
        assert_eq!(b.reach(8, 1, None).grants, 1);
        assert!(b.store(0x100, 16, 0x70000000)); // END
        b.dmac.reg(0x9030, Some(0x100));
        b.dmac.reg(0x9000, Some(0x105));
        assert_eq!(b.reach(1, 1, None).grants, grants);
    }
}

#[test]
fn dma_cannot_exclude_an_interrupt_in_replaceable_vif_data() {
    for (dest, quiet) in [(0x110, 0), (0x120, u32::MAX)] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.dmac.reg(0xd010, Some(dest));
        b.dmac.reg(0xd020, Some(1));
        b.dmac.reg(0xd000, Some(0x100));
        assert_eq!(b.reach(8, 1, None).grants, 1);
        b.dmac.reg(0x9010, Some(0x100));
        b.dmac.reg(0x9020, Some(2));
        b.dmac.reg(0x9000, Some(0x101));
        let reach = b.reach(1, 2, b.vif[1].scan());
        assert_eq!(reach.grants, 2);
        assert_eq!(reach.quiet, quiet);
    }
}

#[test]
fn vif_replace_updates_only_unmasked_row_components() {
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for word in [
        0x30000000, 11, 12, 13, 14,         // STROW
        0x05000003, // STMOD replacement
        0x20000000, 0x00005501, // STMASK: row for X, then all row
        0x7c020000, 1, 2, 3, 4, 5, 6, 7, 8,
    ] {
        b.vif_word(1, word);
    }
    let expected = 4u128 << 96 | 3 << 64 | 2 << 32 | 11;
    assert_eq!(b.vu1.quad(0), expected);
    assert_eq!(b.vu1.quad(1), expected);
}

#[test]
fn zero_compare_interrupts_on_wrap_and_needs_a_new_edge_to_retrigger() {
    use cpu_r5900::EeBus;
    let mut machine = Machine::new(None, 0).unwrap();
    let b = &mut machine.board;
    // An HBLANK alarm over the end of the counter first arms COMP=0
    // with overflow IRQ disabled, then schedules the remaining lines.
    let line = 1 << 12;
    b.regs.timers[3] = [0xfffe, 0x183, 0, 0, 0];
    b.advance_timers(1, true);
    assert_eq!(b.regs.stat & line, 0);
    b.advance_timers(1, false);
    assert_eq!(b.regs.timers[3][0], 0xffff);
    b.advance_timers(1, true);
    assert_eq!(b.regs.stat & line, line);
    assert_eq!(b.regs.timers[3], [0, 0x583, 0, 0, 0]);
    // Acknowledging INTC alone leaves the compare flag set.
    assert!(b.store(0x1000f000, 4, line.into()));
    assert!(b.store(0x10001800, 4, 0xffff));
    b.advance_timers(1, true);
    assert_eq!(b.regs.stat & line, 0);
    assert!(b.store(0x10001810, 4, 0x583));
    assert!(b.store(0x10001820, 4, 2));
    b.advance_timers(1, true);
    assert_eq!(b.regs.stat & line, 0);
    b.advance_timers(1, true);
    assert_eq!(b.regs.stat & line, line);
}

#[test]
fn zero_compare_and_overflow_can_latch_together_on_divided_clocks() {
    let mut machine = Machine::new(None, 0).unwrap();
    let b = &mut machine.board;
    for (id, period) in [(0, 2), (1, 32), (2, 512)] {
        // Zero-return must neither suppress overflow nor divide by zero.
        b.regs.timers[0] = [0xffff, 0x3c0 | id, 0, 0, 0];
        assert_eq!(b.timer_deadline(), period);
        b.advance_timers(period - 1, false);
        assert_eq!(b.regs.timers[0][1], 0x3c0 | id);
        b.advance_timers(1, false);
        assert_eq!(b.regs.timers[0], [0, 0xfc0 | id, 0, 0, 0]);
        assert_eq!(b.regs.stat & 512, 512);
        b.regs.stat &= !512;
    }
}

#[test]
fn idle_dma_setup_retires_in_a_burst_and_str_remains_a_boundary() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let mut cpu = Cpu::new(0);
    cpu.gpr[1] = 0x10009000;
    cpu.gpr[2] = 0x80001230;
    cpu.gpr[3] = 0x10002;
    cpu.gpr[4] = 0x101;
    for (i, word) in [
        0xac220010u32,
        0xac230020,
        0x8c250010,
        0x8c260020,
        0xac240000,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(b.store(i as u32 * 4, 4, word.into()));
    }
    assert_eq!(cpu.run_plain_until_scalar(b, 5), 4);
    assert_eq!(cpu.pc, 16);
    assert_eq!(cpu.gpr[5] as u64, 0xffff_ffff_8000_1230);
    assert_eq!(cpu.gpr[6], 2);
    assert!(!b.dmac.armed(1));
    cpu.step(b);
    assert!(b.dmac.armed(1));
    assert!(!b.burst_store(0x10009010, 0, 0));
    assert_eq!(b.dmac.reg(0x9010, None), 0x80001230);
    assert!(b.burst_store(0x1000d010, 0x100, 2));
    let pointer = b.dmac.reg(0xd010, None);
    for drain in [2, 3] {
        b.dmac.reg(0xe000, Some(1 | drain << 2));
        assert!(!b.burst_store(0x1000d010, 0x140, 2));
        assert_eq!(b.dmac.reg(0xd010, None), pointer);
    }
    assert!(!b.burst_store(0x1000e010, u32::MAX, 0));
    assert!(!b.burst_store(0x1000a014, 5, 0));
}

#[test]
fn grouped_acknowledgement_never_moves_across_a_pending_edge() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    b.regs.stat = 7;
    b.regs.mask = 2;
    assert!(!b.burst_store(0x1000f000, 1, 1));
    assert!(!b.burst_store(0x1000f000, 2, 0));
    assert!(!b.burst_store(0x1000f010, 1, 0));
    assert_eq!(b.regs.stat, 7);
    assert!(b.burst_store(0x1000f000, 1, 0));
    assert_eq!(b.regs.stat, 6);
    b.lockstep = true;
    assert!(!b.burst_store(0x1000f000, 4, 0));
    assert!(!b.burst_store(0x10009010, 1, 0));
    assert_eq!(b.regs.stat, 6);
}

#[test]
fn only_unguarded_idle_dma_registers_retire_in_a_burst() {
    use cpu_r5900::EeBus;
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    assert!(b.burst_store(0x1000d080, 0x23fff, 12));
    assert_eq!(b.dmac.reg(0xd080, None), 0x3ff0);
    assert!(b.burst_store(0x10009000, 0x45, 1));
    assert_eq!(b.dmac.reg(0x9000, None), 0x45);
    assert!(!b.burst_store(0x10009000, 0x145, 2));
    assert!(!b.dmac.armed(1));
    assert!(!b.burst_store(0x1000a080, 1, 2));
    assert!(!b.burst_store(0x1000d084, 7, 2));
    assert!(b.burst_store(0x1000e020, 2, 7));
    assert!(!b.dmac.condition());
    b.dmac.reg(0xd000, Some(0x100));
    assert!(!b.burst_store(0x1000d080, 0, 0));
    assert!(!b.burst_store(0x1000d000, 0, 0));
    assert_eq!(b.dmac.reg(0xd080, None), 0x3ff0);
    assert!(b.dmac.armed(8));
    b.lockstep = true;
    assert!(!b.burst_store(0x1000e020, 0, 0));
    assert!(!b.burst_store(0x1000d480, 0, 0));
    assert!(!b.dmac.condition());
}

#[test]
fn bc0_observes_changed_selection_and_acknowledgement_during_dma() {
    for credit in 0..=1 {
        let mut cleared = false;
        let mut pending = false;
        for delay in 0..=10 {
            let run = |lockstep, register| {
                let mut m = Machine::new(None, 0).unwrap();
                m.board.lockstep = lockstep;
                m.credit = credit;
                let mut program = vec![0; delay];
                // SW followed by BC0TL and an increment in its delay slot.
                // D_PCR selects the running channel. D_STAT clears its
                // completion only if the transfer has already finished.
                program.push(0xac220000);
                program.extend([0x41030001, 0x25080001].repeat(24));
                interruptible(&mut m, &program, &[(1, register), (2, 256)]);
                m.cpu.cop0.regs[11] = 5000;
                let dma = &mut m.board.dmac;
                dma.reg(0xe000, Some(3));
                if register == 0x1000e010 {
                    dma.reg(0xe020, Some(256));
                }
                dma.reg(0xd010, Some(0x4000));
                dma.reg(0xd020, Some(3));
                dma.reg(0xd000, Some(256));
                m.run_budget(&mut 28);
                (m.board.dmac.condition(), m.cpu.pc, m.cpu.gpr)
            };
            for at in [0x1000e010, 0x1000e020] {
                let scalar = run(true, at);
                assert_eq!(
                    run(false, at),
                    scalar,
                    "{at:#x} phase={credit}, delay={delay}"
                );
                if at == 0x1000e010 {
                    cleared |= !scalar.0 && scalar.2[8] == 0;
                    pending |= scalar.0 && scalar.2[8] != 0;
                }
            }
        }
        assert!(cleared && pending);
    }
}

#[test]
fn scratchpad_setup_retires_together_before_the_start_write() {
    use cpu_r5900::{Cpu, EeBus};
    let mut m = Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let mut cpu = Cpu::new(0);
    cpu.gpr[1] = 0x1000d000;
    cpu.gpr[2] = 0x80023fff;
    cpu.gpr[3] = 0x100;
    for (i, word) in [
        0xac220080u32, // SW r2, SPR_FROM.SADR
        0xac220010,    // SW r2, SPR_FROM.MADR
        0xac231020,    // SW r3, D_PCR
        0xac200000,    // SW zero, SPR_FROM.CHCR
        0xac230000,    // SW r3, SPR_FROM.CHCR (STR)
    ]
    .into_iter()
    .enumerate()
    {
        assert!(b.store(i as u32 * 4, 4, word.into()));
    }
    assert!(b.dmac.condition());
    assert_eq!(cpu.run_plain_until_scalar(b, 5), 4);
    assert_eq!(cpu.pc, 16);
    assert_eq!(b.dmac.reg(0xd080, None), 0x3ff0);
    assert_eq!(b.dmac.reg(0xd010, None), 0x23ff0);
    assert!(!b.dmac.condition());
    assert!(!b.dmac.armed(8));
    cpu.step(b);
    assert!(b.dmac.armed(8));
}

#[test]
fn a_priority_change_releases_the_scratchpad_on_the_next_bus_grant() {
    for credit in 0..=1 {
        for count in [0, 1, 7, 36] {
            for mode in [1, 3] {
                let run = |lockstep| {
                    let mut m = Machine::new(None, 0).unwrap();
                    m.credit = credit;
                    let b = &mut m.board;
                    b.lockstep = lockstep;
                    // LW/BEQZ/NOP polls the destination. After it changes
                    // the EE counts how many iterations it can still run.
                    b.write_words(0, &[0x8c220000, 0x1040fffe, 0, 0x24630001, 0x1000fffe, 0]);
                    b.scratch.as_mut_slice()[0] = 42;
                    // Only VIF1 can run until its END tag clears PCE.
                    b.write_words(0x400, &[0x10000000 | count]);
                    b.write_words(0x410 + 16 * count, &[0x78000000]);
                    b.dmac.reg(0xe000, Some(mode));
                    b.dmac.reg(0xe020, Some(0x80020000));
                    b.dmac.reg(0x9030, Some(0x400));
                    b.dmac.reg(0x9000, Some(0x105));
                    b.dmac.reg(0xd010, Some(0x1000));
                    b.dmac.reg(0xd020, Some(4));
                    b.dmac.reg(0xd000, Some(0x100));
                    m.cpu = cpu_r5900::Cpu::new(0);
                    m.cpu.write(1, 0x1000);
                    m.run_budget(&mut 120);
                    assert_eq!(m.cpu.gpr[2], 42);
                    assert_eq!(m.board.dmac.reg(0xe020, None), 0x20000);
                    assert_eq!(m.board.dmac.reg(0xe010, None), 0x102);
                    (m.cpu.gpr[3], m.cpu.pc)
                };
                assert_eq!(
                    run(false),
                    run(true),
                    "phase={credit}, count={count}, mode={mode}"
                );
            }
        }
    }
}

#[test]
fn a_poll_sees_a_masked_vu0_break_at_the_issue_cycle() {
    for (kind, enable) in [(0, 0), (1 << 28, 4), (1 << 27, 8)] {
        for (length, credit) in (5..29).flat_map(|n| [(n, 0), (n, 1)]) {
            let run = |lockstep| {
                let mut m = Machine::new(None, 0).unwrap();
                m.board.lockstep = lockstep;
                m.credit = credit;
                let program = [
                    0x4a000038, // VCALLMS
                    0x8d2a0000, // LW r10, INTC_STAT
                    0x314a0040, // ANDI r10, 64
                    0x1140fffd, // BEQZ r10, back to LW
                    0, 0x400b4800, // MFC0 r11, Count
                    0x1000ffff, 0,
                ];
                interruptible(&mut m, &program, &[(9, 0x1000f000)]);
                m.cpu.cop0.regs[11] = 5000;
                m.board.regs.mask = 0;
                m.board.vu0.set_control(28, enable);
                let pairs = m.board.vu0.code_mut().as_chunks_mut::<8>().0;
                pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
                if kind == 0 {
                    pairs[length][..4].copy_from_slice(&0x7e000000u32.to_le_bytes());
                } else {
                    pairs[length][4..].copy_from_slice(&(0x2ffu32 | kind).to_le_bytes());
                }
                m.run_budget(&mut 80);
                assert_eq!(m.cpu.gpr[20], 0);
                (m.cpu.pc, m.cpu.gpr[10], m.cpu.gpr[11], m.board.regs.stat)
            };
            let scalar = run(true);
            assert_eq!(scalar.1, 64);
            assert_eq!(
                run(false),
                scalar,
                "kind {kind:x}, after {length}, phase {credit}"
            );
        }
    }
}

#[test]
fn mfifo_streams_stop_at_holes_and_forced_bits_in_the_ring_mask() {
    use cpu_r5900::EeBus;
    for (mask, base) in [(0x50, 0x100), (0x70, 0x120)] {
        let setup = |m: &mut Machine| {
            let b = &mut m.board;
            b.dmac.reg(0xe000, Some(9));
            b.dmac.reg(0xe040, Some(mask));
            b.dmac.reg(0xe050, Some(base));
            b.dmac.reg(0x9010, Some(base));
            b.dmac.reg(0x9020, Some(8));
            b.dmac.reg(0x9030, Some(0x140));
            b.dmac.reg(0x9000, Some(0x10000105)); // CNT
            b.vif_word(1, 0x6c080000);
            b.dmac.reg(0xd010, Some(0x140));
            for i in 0..8 {
                assert!(b.store(0x100 + i * 16, 16, u128::from(i + 1)));
            }
        };
        let mut m = Machine::new(None, 0).unwrap();
        setup(&mut m);
        let b = &mut m.board;
        b.advance(8, false, 0);
        // 0x110 wraps to 0x100 with the hole. With bit 5 forced
        // by the base, the successor of 0x130 is 0x160.
        let expected = if base == 0x100 {
            [1, 2, 1, 2]
        } else {
            [3, 4, 7, 8]
        };
        for (i, value) in expected.into_iter().enumerate() {
            assert_eq!(b.vu1.quad(i as u16), value);
        }
        windows_match_lockstep(setup, 8, 0);
    }
}

#[test]
fn vif0_payload_windows_preserve_polls_data_wrap_and_interrupts() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(1));
        b.dmac.reg(0x8010, Some(0x80));
        b.dmac.reg(0x8020, Some(8));
        b.dmac.reg(0x8000, Some(0x101));
        b.vif_word(0, 0xec0600fe); // Interrupt on the last V4-32 vector.
        for i in 0..6 {
            assert!(b.store(0x80 + 16 * i, 16, u128::from(i + 1)));
        }
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    b.deadline(32, 0);
    assert_eq!(b.wait_devices(12, 0, &[(0x10008020, 8)]), 2);
    b.advance(2, false, 0);
    assert_eq!(b.dmac.reg(0x8020, None), 7);
    b.advance(8, false, 0);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.grouped[0], 4);
    assert_eq!(b.vu0.quad(254), 1);
    assert_eq!(b.vu0.quad(0), 3);
    assert_eq!(b.vu0.quad(2), 5);
    assert_eq!(b.regs.stat & 16, 0);
    b.advance(2, false, 0);
    assert_eq!(b.vu0.quad(3), 6);
    assert_eq!(b.regs.stat & 16, 16);
    for credit in [0, 1, 6] {
        windows_match_lockstep(setup, 16, credit);
    }
}

#[test]
fn path3_mfifo_windows_stop_at_wrap_producer_and_empty_grant() {
    use cpu_r5900::EeBus;
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(13));
        b.dmac.reg(0xe040, Some(0xf0));
        b.dmac.reg(0xe050, Some(0x100));
        b.dmac.reg(0xd010, Some(0x120));
        b.dmac.reg(0xa010, Some(0x1d0));
        b.dmac.reg(0xa020, Some(8));
        b.dmac.reg(0xa030, Some(0x140));
        b.dmac.reg(0xa000, Some(0x10000105));
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8010));
        assert!(b.gif.enqueue(0));
        for i in 0..16 {
            assert!(b.store(0x100 + i * 16, 16, u128::from(i + 1)));
        }
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    assert_eq!(b.dmac.stream_words(2), 3);
    b.advance(6, false, 0);
    assert_eq!(b.dmac.reg(0xa010, None), 0x100);
    assert_eq!(b.dmac.stream_words(2), 2);
    b.advance(4, false, 0);
    assert_eq!(b.dmac.stream_words(2), 0);
    assert_eq!(b.dmac.reg(0xe010, None) & 1 << 14, 0);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.grouped[2], 5);
    b.advance(2, false, 0);
    assert_ne!(b.dmac.reg(0xe010, None) & 1 << 14, 0);
    assert_eq!(b.dmac.reg(0xa020, None), 3);
    for credit in [0, 1] {
        windows_match_lockstep(setup, 16, credit);
    }
}

#[test]
fn synchronized_device_writes_retire_only_the_store() {
    use cpu_r5900::{Cpu, EeBus};
    for (address, value) in [
        (0x1000f000u32, 32),
        (0x1000f010, 32),
        (0x1000e010, 1 << 16),
        (0x10009000, 0x101),
    ] {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.regs.mask = 32;
        b.regs.stat = 32;
        b.write_words(0, &[0x24630001, 0xac220000, 0x24630001]);
        let mut cpu = Cpu::new(0);
        cpu.gpr[1] = address.into();
        cpu.gpr[2] = value;
        let initial = b.load(address, 4).unwrap();
        assert_eq!(cpu.run_plain_until_scalar(b, 3), 1);
        assert_eq!(b.load(address, 4), Some(initial));
        assert_eq!(cpu.run_plain_until_scalar(b, 2), 1, "{address:#x}");
        assert_eq!(cpu.pc, 8);
        assert_eq!(cpu.gpr[3], 1);
        assert_eq!(
            b.load(address, 4),
            Some(if address >= 0x1000f000 { 0 } else { value })
        );
    }
}

#[test]
fn synchronized_device_writes_preserve_edges_in_delay_slots() {
    let run = |lockstep, credit, ticks| {
        let mut m = Machine::new(None, 0).unwrap();
        m.board.lockstep = lockstep;
        m.credit = credit;
        // Toggle INTC_MASK in a taken delay slot. The following store
        // starts VIF1 and must not inherit cycles from the branch.
        interruptible(
            &mut m,
            &[
                0x10000002, 0xac220000, 0x24840001, 0xac650000, 0x8c660020, 0xac22fff0, 0x8c670010,
                0x1000ffff, 0,
            ],
            &[(1, 0x1000f010), (2, 32), (3, 0x10009000), (5, 0x101)],
        );
        m.board.regs.stat = 32;
        m.board.dmac.reg(0xe000, Some(1));
        m.board.dmac.reg(0x9010, Some(0x3000));
        m.board.dmac.reg(0x9020, Some(3));
        let mut left = ticks;
        m.run_budget(&mut left);
        assert_eq!(m.cpu.gpr[4], 0);
        snapshot(&mut m)
    };
    for credit in [0, 1] {
        for ticks in [2, 3, 5, 12] {
            assert!(
                run(false, credit, ticks) == run(true, credit, ticks),
                "credit {credit} at tick {ticks}"
            );
        }
    }
}

#[test]
fn path3_external_payload_reports_empty_before_grouping_and_keeps_its_address() {
    let setup = |m: &mut Machine| {
        let b = &mut m.board;
        b.dmac.reg(0xe000, Some(13));
        b.dmac.reg(0xe040, Some(0xf0));
        b.dmac.reg(0xe050, Some(0x100));
        b.dmac.reg(0xd010, Some(0x120));
        b.dmac.reg(0xa010, Some(0x3e0));
        b.dmac.reg(0xa020, Some(6));
        b.dmac.reg(0xa030, Some(0x120));
        b.dmac.reg(0xa000, Some(0x30000105)); // REF outside the ring
        assert!(!b.gif.push(&mut b.gs, 3, 2 << 58 | 0x8010));
        assert!(b.gif.enqueue(0));
    };
    let mut m = Machine::new(None, 0).unwrap();
    setup(&mut m);
    let b = &mut m.board;
    assert_eq!(b.dmac.stream_words(2), 0);
    b.advance(2, false, 0);
    assert_ne!(b.dmac.reg(0xe010, None) & 1 << 14, 0);
    assert_eq!(b.dmac.stream_words(2), 4);
    b.advance(8, false, 0);
    assert_eq!(b.dmac.reg(0xa010, None), 0x430);
    assert_eq!(b.dmac.reg(0xa020, None), 1);
    #[cfg(feature = "ps2-metrics")]
    assert_eq!(b.metrics.grouped[2], 4);
    windows_match_lockstep(setup, 14, 0);
}
