//! The IOP processor ahead of the board. Most of its instructions touch only
//! its own registers and RAM, so the EE need not stop at each IOP cycle.
//! Anything that could notice takes the remaining ones back first.
use super::{Board, DiscRequest, iop_bus::IopBus};
use cpu_r3000a::{Cpu, PlainMemory, Registers};

// Bound the undo log and the maximum amount of replay. Storage, IRQ,
// beam and device deadlines can all end a lead earlier.
const LIMIT: u32 = if cfg!(feature = "ps2-long-windows") {
    512
} else {
    128
};

#[derive(Default)]
pub(super) struct IopLead {
    /// Cycles that the board has yet to spend.
    pub left: u32,
    total: u32,
    start: Option<Registers>,
    // Its interrupt input, which no device changes during a lead.
    irq: bool,
}

/// Run up to the next device access. An exception stays inside the processor.
fn run(cpu: &mut Cpu, bus: &mut impl PlainMemory, limit: u32) -> u32 {
    let mut n = 0;
    while n < limit {
        n += cpu.run_iop(bus, limit - n);
        if n == limit || !cpu.next_is_internal(bus) {
            break;
        }
        cpu.step(bus);
        n += 1;
    }
    n
}

impl Board {
    /// EE cycles up to and including the next IOP cycle that can affect
    /// another device, `credit` of which have passed since the last one.
    /// `until` is the distance to the next event outside the IOP.
    pub(super) fn iop_window(&mut self, credit: u32, until: u32) -> u32 {
        let Some(rom) = &self.rom else {
            return u32::MAX;
        };
        if self.dmac.reaches_iop(&self.iop.sif) {
            // Each IOP cycle can now move data into its RAM.
            self.sync_iop();
        } else if self.ahead.left == 0 && !self.lockstep() {
            let limit = self.iop.quiet_ticks().min((credit + until) / 8).min(LIMIT);
            if limit != 0 {
                self.ahead.start = Some(self.iop_cpu.registers());
                self.ahead.irq = self.iop.irq();
                self.iop.undo.clear();
                self.iop_cpu.set_external_irq(self.ahead.irq);
                let bus = &mut IopBus::<true>(&mut self.iop, rom);
                self.ahead.total = run(&mut self.iop_cpu, bus, limit);
                self.ahead.left = self.ahead.total;
            }
        }
        8 * (self.ahead.left + 1) - credit
    }

    /// Return the processor to the board's clock.
    pub(super) fn sync_iop(&mut self) {
        let left = std::mem::take(&mut self.ahead.left);
        if left == 0 {
            return;
        }
        let ram = self.iop.ram.as_mut_slice();
        while let Some((at, old)) = self.iop.undo.pop() {
            ram[at as usize..][..4].copy_from_slice(&old.to_le_bytes());
        }
        let (Some(start), Some(rom)) = (&self.ahead.start, &self.rom) else {
            return;
        };
        self.iop_cpu.restore(start);
        self.iop_cpu.set_external_irq(self.ahead.irq);
        let done = self.ahead.total - left;
        let bus = &mut IopBus::<false>(&mut self.iop, rom);
        let n = run(&mut self.iop_cpu, bus, done);
        debug_assert_eq!(n, done);
    }

    /// Advance the IOP and its devices by `ticks`, at most one of which the
    /// processor has not run yet.
    pub(super) fn clock_iop(
        &mut self,
        ticks: u32,
        hblank: bool,
        breakpoints: &[u32],
    ) -> Option<DiscRequest> {
        if self.iop.sif.reset {
            self.sync_iop();
            self.iop.sif.reset = false;
            self.iop_cpu = Cpu::power_on_iop();
        }
        if ticks == 0 && !hblank {
            return None;
        }
        let ahead = ticks.min(self.ahead.left);
        self.ahead.left -= ahead;
        let mut due = ticks;
        if ahead != ticks {
            if ahead != 0 {
                // The devices have to arrive before the processor uses one.
                self.iop.advance(ahead, false);
                let request = self.iop.drive(|cd| cd.advance(ahead));
                debug_assert!(request.is_none());
                due -= ahead;
            }
            self.step_iop(due, breakpoints);
        }
        if self.ahead.left != 0 && !self.iop.dma_waiting() {
            // The EE has just sent something to IOP RAM.
            self.sync_iop();
        }
        self.iop.advance(due, hblank);
        if due == 0 {
            return None;
        }
        self.iop.drive(|cd| cd.advance(due))
    }

    fn step_iop(&mut self, ticks: u32, _breakpoints: &[u32]) {
        let Some(rom) = &self.rom else { return };
        let cpu = &mut self.iop_cpu;
        let mut bus = IopBus::<false>(&mut self.iop, rom);
        let mut left = ticks;
        while left != 0 {
            cpu.set_external_irq(bus.0.irq());
            // ps2-debug: single steps, reporting the listed addresses.
            #[cfg(feature = "ps2-debug")]
            if !_breakpoints.is_empty() {
                let pc = cpu.pc();
                if _breakpoints.contains(&pc) {
                    let r = |i| cpu.reg(i);
                    if std::env::var_os("OBELISK_PS2_IOP_TTY").is_some() {
                        let at = (r(5) & 0x1fffff) as usize;
                        if matches!(r(4), 1 | 2)
                            && let Some(data) = bus.0.ram.as_slice()[at..].get(..r(6) as usize)
                        {
                            super::iop_bus::print_tty(data);
                        }
                    } else {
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
                }
                cpu.step(&mut bus);
                left -= 1;
                continue;
            }
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.iop_bursts += 1;
            }
            left -= cpu.run_iop(&mut bus, left);
            if left != 0 {
                if cfg!(feature = "ps2-debug") {
                    super::iop_bus::DEBUG_IOP_PC
                        .store(cpu.pc(), std::sync::atomic::Ordering::Relaxed);
                }
                cpu.step(&mut bus);
                left -= 1;
                // ps2-debug: the IOP caller of each traced CDVD command.
                if cfg!(feature = "ps2-debug")
                    && super::iop_bus::DEBUG_NCMD.swap(false, std::sync::atomic::Ordering::Relaxed)
                {
                    trace_command(cpu, bus.0.ram.as_slice());
                }
            }
        }
    }
}

fn trace_command(cpu: &Cpu, ram: &[u8]) {
    let names = [
        "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
        "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp",
        "fp", "ra",
    ];
    let regs: Vec<_> = (1..32)
        .map(|i| format!("{}={:#x}", names[i], cpu.reg(i as u8)))
        .collect();
    let pc = super::iop_bus::DEBUG_IOP_PC.load(std::sync::atomic::Ordering::Relaxed);
    eprintln!("NCMD at IOP pc={pc:#x} {}", regs.join(" "));
    let sp = cpu.reg(29) as usize & 0x1fffff;
    let words: Vec<_> = (0..160)
        .map(|i| (sp + 4 * i) & 0x1ffffc)
        .map(|a| {
            format!(
                "{a:x}:{:x}",
                u32::from_le_bytes(ram[a..a + 4].try_into().unwrap())
            )
        })
        .collect();
    eprintln!("NCMD stack {}", words.join(" "));
}

#[test]
fn an_iop_lead_matches_single_ticks_after_a_rewind() {
    use super::Machine;
    let setup = || {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.rom = Some(super::firmware::Rom::new().unwrap());
        b.iop_cpu = cpu_r3000a::Cpu::new(0);
        // A counter loop that stores to IOP RAM on every pass.
        for (i, w) in [0x2508_0001u32, 0xac08_0100, 0x0800_0000, 0]
            .into_iter()
            .enumerate()
        {
            b.iop.ram.as_mut_slice()[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        b.iop.advance(1, false);
        m
    };
    for consumed in [0, 1, 37, 99, 100] {
        let mut lead = setup();
        let mut single = setup();
        single.board.lockstep = true;
        assert!(lead.board.iop_window(0, 800) > 8);
        assert_ne!(lead.board.ahead.left, 0);
        assert_eq!(single.board.iop_window(0, 800), 8);
        for m in [&mut lead, &mut single] {
            let mut left = consumed;
            while left > 0 {
                let n = left.min(8);
                assert!(m.board.clock_iop(n, false, &[]).is_none());
                left -= n;
            }
        }
        // Saving rewinds the lead and replays the consumed ticks.
        assert!(super::scheduler::snapshot(&mut lead) == super::scheduler::snapshot(&mut single));
        assert_eq!(lead.board.ahead.left, 0);
    }
}

#[test]
fn an_iop_lead_passes_interrupt_handlers_and_a_seeking_drive() {
    use super::{Machine, scheduler::snapshot};
    let setup = |lockstep| {
        let mut m = Machine::new(None, 0x14).unwrap();
        let b = &mut m.board;
        b.lockstep = lockstep;
        b.rom = Some(super::firmware::Rom::new().unwrap());
        b.iop_cpu = Cpu::new(0);
        // Enable interrupts, then count and add up a word of the sector.
        let main = [
            0x3409_0401u32, // ORI r9, r0, 0x401
            0x4089_6000,    // MTC0 r9, SR
            0x2508_0001,    // ADDIU r8, r8, 1
            0xac08_1100,    // SW r8, 0x1100(r0)
            0x8c0a_1000,    // LW r10, 0x1000(r0)
            0,
            0x016a_5821, // ADDU r11, r11, r10
            0x0800_0002, // J to the ADDIU
            0,
        ];
        // Count, spend some time, acknowledge every line and return.
        let handler = [
            0x258c_0001u32, // ADDIU r12, r12, 1
            0x341a_0014,    // ORI r26, r0, 20
            0x275a_ffff,    // ADDIU r26, r26, -1
            0x1740_fffe,    // BNE r26, r0, to the ADDIU
            0xac0c_1104,    // SW r12, 0x1104(r0)
            0x3c1a_1f80,    // LUI r26, 0x1f80
            0xaf40_1070,    // SW r0, 0x1070(r26)
            0x401a_7000,    // MFC0 r26, EPC
            0,
            0x0340_0008, // JR r26
            0x4200_0010, // RFE
        ];
        let ram = b.iop.ram.as_mut_slice().as_chunks_mut::<4>().0;
        for (at, code) in [(0, &main[..]), (32, &handler[..])] {
            for (dst, w) in ram[at..].iter_mut().zip(code) {
                *dst = w.to_le_bytes();
            }
        }
        // A timer that starts again every 997 cycles, and a sector whose
        // DMA channel is ready long before the drive.
        for (a, v) in [
            (0x1f80_1488, 997),
            (0x1f80_1484, 0x58),
            (0x1f80_1074, 1 << 14 | 1 << 2),
            (0x1f80_1078, 1),
            (0x1f80_10b0, 0x1000),
            (0x1f80_10b4, 0x0001_0204),
            (0x1f80_10b8, 0x0100_0200),
        ] {
            b.iop.store(a, 4, v);
        }
        for byte in [16, 0, 0, 0, 1, 0, 0, 0] {
            b.iop.cdvd.write(5, byte);
        }
        b.iop.cdvd.write(4, 8);
        m
    };
    let (mut lead, mut single) = (setup(false), setup(true));
    let seek = lead.board.iop.cdvd.ticks_to_read().unwrap();
    assert!(seek > 5000);
    let (mut left, mut windows, mut inside) = (seek + 3000, 0, 0);
    while left != 0 {
        let b = &mut lead.board;
        let sector = b.iop.cdvd.ticks_to_read().unwrap_or(left);
        let mut n = b.iop_window(0, 8 * left).min(8 * sector) / 8;
        n = n.min(left);
        inside += u32::from(b.ahead.left != 0 && b.ahead.irq);
        windows += u32::from(left > 3000);
        // Often the EE stops early, and sometimes somebody looks.
        if windows % 3 == 0 {
            n = n.div_ceil(2);
        }
        if b.clock_iop(n, false, &[]).is_some() {
            b.iop.cdvd.supply(&[0x11; 2048], true);
        }
        for _ in 0..n {
            let b = &mut single.board;
            assert_eq!(b.iop_window(0, 800), 8);
            if b.clock_iop(1, false, &[]).is_some() {
                b.iop.cdvd.supply(&[0x11; 2048], true);
            }
        }
        left -= n;
        if windows % 9 == 0 && left > 2000 || left == 0 {
            assert!(snapshot(&mut lead) == snapshot(&mut single), "{left}");
        }
    }
    // The channel has written all 516 words, also those behind the counters.
    let cpu = &lead.board.iop_cpu;
    assert!(lead.board.iop.ram.as_slice()[0x1108..0x180c] == [0x11; 0x704]);
    assert_eq!(lead.board.iop.load(0x1f80_10b8, 4) >> 24 & 1, 0);
    assert!(cpu.reg(11) != 0 && cpu.reg(12) > seek / 1000);
    assert!(
        windows < seek / 30 && inside > seek / 1000,
        "{windows} {inside}"
    );
}

#[test]
fn longer_windows_rewind_iop_writes_across_the_lead_limit() {
    use super::{Machine, scheduler::snapshot};
    let setup = || {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.rom = Some(super::firmware::Rom::new().unwrap());
        b.iop_cpu = cpu_r3000a::Cpu::new(0);
        // Repeated stores to the same address test reverse undo order.
        for (i, w) in [0x2508_0001u32, 0xac08_1000, 0x0800_0000, 0]
            .into_iter()
            .enumerate()
        {
            b.iop.ram.as_mut_slice()[4 * i..][..4].copy_from_slice(&w.to_le_bytes());
        }
        b.iop.advance(1, false);
        m
    };
    for ticks in [1, LIMIT / 4 + 1, LIMIT / 2 + 1, LIMIT - 1, LIMIT] {
        let mut fast = setup();
        let mut slow = setup();
        slow.board.lockstep = true;
        assert_eq!(fast.board.iop_window(0, 8192), 8 * (LIMIT + 1));
        for _ in 0..ticks {
            assert!(fast.board.clock_iop(1, false, &[]).is_none());
            assert!(slow.board.clock_iop(1, false, &[]).is_none());
        }
        assert!(
            snapshot(&mut fast) == snapshot(&mut slow),
            "rewind after {ticks}"
        );
    }
}
