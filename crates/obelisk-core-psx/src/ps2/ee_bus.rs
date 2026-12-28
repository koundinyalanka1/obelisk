use super::{Board, Cpu, Vu0, scheduler::IRQ_LATENCY};
use cpu_r5900::EeBus;

impl Board {
    // The inlined bus entry points handle main RAM directly. Keep the
    // device and mirror checks out of the ordinary instruction path.
    fn mapped_load(&mut self, a: u32, n: usize) -> Option<u128> {
        if a >> 15 == 0x11008000 >> 15 {
            self.sync_vu1();
        }
        if (0x1a000000..0x1fc00000).contains(&a) {
            self.sync_iop();
        }
        if let Some(data) = self.mapped_memory(a) {
            return Self::read_bytes(data, n);
        }
        let r = self
            .io(a, None, n)
            .map(|v| v & (u128::MAX >> (128 - 8 * n)));
        if r.is_none() {
            emu_common::probe::gap("EE-unmapped-read", a);
        }
        if r.is_none() && super::debug_env("OBELISK_PS2_TRACE") {
            eprintln!("EE unmapped load {a:#010x} n={n}");
        }
        r
    }

    fn mapped_store(&mut self, addr: u32, n: usize, v: u128) -> bool {
        let a = addr as usize;
        if addr >> 15 == 0x11008000 >> 15 {
            self.sync_vu1();
        }
        if (0x1a000000..0x1fc00000).contains(&addr) {
            self.sync_iop();
        }
        let data = match addr {
            0x70000000..=0x70003fff => &mut self.scratch.as_mut_slice()[a & 16383..],
            0x11000000..=0x11003fff => &mut self.vu0.code_mut()[a & 4095..],
            0x11004000..=0x11007fff => &mut self.vu0.data[a & 4095..],
            0x11008000..=0x1100bfff => &mut self.vu1.code_mut()[a & 16383..],
            0x1100c000..=0x1100ffff => &mut self.vu1.data[a & 16383..],
            0x1c000000..=0x1c1fffff => &mut self.iop.ram.as_mut_slice()[a & 0x1fffff..],
            _ => {
                let ok = self.io(addr, Some(v), n).is_some();
                if !ok {
                    emu_common::probe::gap("EE-unmapped-write", addr);
                }
                if !ok && super::debug_env("OBELISK_PS2_TRACE") {
                    eprintln!("EE unmapped store {addr:#010x} n={n} v={v:#x}");
                }
                return ok;
            }
        };
        Self::write_bytes(data, n, v)
    }

    #[inline]
    fn read_bytes(data: &[u8], n: usize) -> Option<u128> {
        // Constant widths let the host issue a single native load
        // without clearing and copying a temporary quadword.
        Some(match n {
            1 => *data.first()? as u128,
            2 => u16::from_le_bytes(*data.first_chunk()?) as u128,
            4 => u32::from_le_bytes(*data.first_chunk()?) as u128,
            8 => u64::from_le_bytes(*data.first_chunk()?) as u128,
            16 => u128::from_le_bytes(*data.first_chunk()?),
            _ => return None,
        })
    }

    #[inline]
    fn write_bytes(data: &mut [u8], n: usize, v: u128) -> bool {
        let Some(dst) = data.get_mut(..n) else {
            return false;
        };
        match n {
            1 => dst[0] = v as u8,
            2 => dst.copy_from_slice(&(v as u16).to_le_bytes()),
            4 => dst.copy_from_slice(&(v as u32).to_le_bytes()),
            8 => dst.copy_from_slice(&(v as u64).to_le_bytes()),
            16 => dst.copy_from_slice(&v.to_le_bytes()),
            _ => return false,
        }
        true
    }

    fn mapped_word(&self, a: u32) -> Option<u32> {
        // A running program can write data memory. VIF uploads can
        // replace either code or data while the EE runs ahead.
        if (0x1100c000..=0x1100ffff).contains(&a) && self.vu1_running()
            || (0x11000000..=0x11007fff).contains(&a) && self.vu0.running
            || (0x11000000..=0x1100ffff).contains(&a) && self.exact != u32::MAX
            || (0x1c000000..=0x1c1fffff).contains(&a) && self.ahead.left != 0
        {
            return None;
        }
        Some(u32::from_le_bytes(*self.mapped_memory(a)?.first_chunk()?))
    }

    fn mapped_memory(&self, addr: u32) -> Option<&[u8]> {
        let a = addr as usize;
        Some(match addr {
            0x70000000..=0x70003fff => &self.scratch.as_slice()[a & 16383..],
            0x11000000..=0x11003fff => &self.vu0.code()[a & 4095..],
            0x11004000..=0x11007fff => &self.vu0.data[a & 4095..],
            0x11008000..=0x1100bfff => &self.vu1.code()[a & 16383..],
            0x1100c000..=0x1100ffff => &self.vu1.data[a & 16383..],
            0x1c000000..=0x1c1fffff => &self.iop.ram.as_slice()[a & 0x1fffff..],
            0x1e000000..=0x1e47ffff | 0x1fc00000..=0x1fffffff => self.rom.as_ref()?.read(addr)?,
            _ => return None,
        })
    }
    pub fn vif_word(&mut self, n: usize, w: u32) {
        let asserted = self.vif[n].irq;
        let running = self.vif_waits_for_unit(n);
        if n == 0 {
            self.vif[0].word(&mut self.vu0, running, &mut self.gif, &mut self.gs, w)
        } else {
            self.claim_vu1(32);
            self.vif[1].word(&mut self.vu1, running, &mut self.gif, &mut self.gs, w)
        }
        self.raise_vif(n, asserted);
    }
    pub(super) fn raise_vif(&mut self, n: usize, asserted: bool) {
        if self.vif[n].irq && !asserted {
            self.regs.stat |= 1 << (4 + n)
        }
    }
    fn vif_status(&self, n: usize) -> u32 {
        self.vif[n].status(self.vif_waits_for_unit(n), &self.gif)
    }
    fn io(&mut self, addr: u32, write: Option<u128>, n: usize) -> Option<u128> {
        let v = write.unwrap_or(0);
        let w = write.map(|v| v as u32);
        let at = addr & 65535;
        let id = at as usize >> 4 & 15;
        let reg = |r: &mut u64| {
            if write.is_some() {
                let shift = 8 * (addr & 7);
                let mask = (u64::MAX >> (64 - 8 * n.min(8))) << shift;
                *r = (*r & !mask) | (((v as u64) << shift) & mask)
            }
            (*r >> (8 * (addr & 7))) as u128
        };
        if addr >> 16 == 0x1200 {
            return Some(match at & !15 {
                0..=0xf0 => reg(&mut self.gs.display[id]),
                0x1000 => {
                    // ps2-debug: GS CSR accesses.
                    if super::debug_env("OBELISK_PS2_CSR") {
                        eprintln!(
                            "GS CSR {} {:#x} stat={:#x}",
                            if w.is_some() { "w" } else { "r" },
                            w.map_or(self.gs.csr, u64::from),
                            self.regs.stat
                        );
                    }
                    if let Some(value) = w {
                        self.gs.csr &= !(value as u64 & 31);
                        if value & 0x300 != 0 {
                            // FLUSH or RESET suspends the current write.
                            self.regs.feedback_line = 0;
                        }
                        if value & 512 != 0 {
                            self.gs.display[13] = 0;
                            self.gif.reset(&mut self.gs);
                            self.gs.csr = 0x551b4000
                        }
                        self.sample_gs_irq();
                    }
                    self.gs.csr as u128
                }
                0x1010 => {
                    let value = reg(&mut self.gs.imr);
                    if w.is_some() {
                        self.sample_gs_irq();
                    }
                    if super::debug_env("OBELISK_PS2_CSR") {
                        eprintln!(
                            "GS IMR {} {value:#x} csr={:#x}",
                            if w.is_some() { "w" } else { "r" },
                            self.gs.csr
                        );
                    }
                    value
                }
                0x1040 => reg(&mut self.gs.busdir),
                0x1080 => reg(&mut self.gs.siglbl),
                _ => {
                    emu_common::probe::register(addr, w.is_some());
                    0
                }
            });
        }
        if (0x1f402000..=0x1f40203f).contains(&addr) {
            let out = self.iop.drive(|c| {
                let mut out = 0u128;
                for i in 0..n.min(16) {
                    let r = addr.wrapping_add(i as u32) & 63;
                    if write.is_some() {
                        c.write(r, (v >> (8 * i)) as u8);
                    } else {
                        out |= (c.read(r) as u128) << (8 * i);
                    }
                }
                out
            });
            return Some(out);
        }
        // The EE reaches these IOP-side devices across the SBUS. That includes
        // the IOP port of the SIF registers, with IOP write semantics:
        // libkernel clears SIF_CTRL bit 5 there before an IOP reboot.
        if matches!(
            addr,
            0x1a000000..=0x1a00ffff
                | 0x1d000000..=0x1d00007f
                | 0x1f801000..=0x1f809fff
                | 0x1f900000..=0x1f9007ff
        ) {
            let n = n.min(4);
            return Some(match w {
                Some(v) => {
                    self.iop.store(addr, n, v);
                    0
                }
                None => self.iop.load(addr, n) as u128,
            });
        }
        if addr >> 16 != 0x1000 {
            return None;
        }
        let value = match at {
            0..=0x183f if id < 4 => {
                let timer = &mut self.regs.timers[at as usize >> 11];
                if let Some(v) = w {
                    timer[id] = if id == 1 {
                        if v & 3 != timer[1] & 3 {
                            timer[4] = 0;
                        }
                        v & 1023 | (timer[1] & !v & 3072)
                    } else {
                        v & 65535
                    }
                }
                timer[id]
            }
            // IPU_CMD and IPU_TOP carry BUSY in bit 63.
            0x2000..=0x203f => {
                // ps2-debug: IPU register writes.
                if let Some(v) = w
                    && super::debug_env("OBELISK_PS2_IPU")
                {
                    let (c, t, b) = (
                        self.ipu.reg(0, None),
                        self.ipu.reg(1, None),
                        self.ipu.reg(2, None),
                    );
                    eprintln!(
                        "IPU w{id} {v:#010x} (before: data={c:#x} ctrl={t:#x} bp={b:#x}) ch3={:#x}/{:#x} ch4={:#x}/{:#x}",
                        self.dmac.reg(0xb000, None),
                        self.dmac.reg(0xb020, None),
                        self.dmac.reg(0xb400, None),
                        self.dmac.reg(0xb420, None)
                    );
                }
                let r = self.ipu.reg(id, w.filter(|_| addr & 7 == 0));
                return Some(u128::from(r >> (8 * (addr & 7))));
            }
            0x3000 => {
                if let Some(v) = w {
                    if v & 1 != 0 {
                        self.gif.reset(&mut self.gs)
                    }
                    self.gif.stopped = v & 8 != 0
                }
                0
            }
            0x3010 => {
                if let Some(v) = w {
                    self.gif.mode = v
                }
                self.gif.mode
            }
            0x3020 => self.gif.status(),
            0x3090 if self.gif.stopped && w.is_none() => self.gif.paused_image().0,
            0x30a0 if self.gif.stopped && w.is_none() => self.gif.paused_image().1,
            0x3800..=0x3fff => {
                let i = at as usize >> 10 & 1;
                let ix = at as usize >> 4 & 63;
                let vif = &mut self.vif[i];
                if let Some(v) = w
                    && ix == 1
                {
                    if v & 1 != 0 {
                        *vif = Default::default()
                    }
                    if v & 8 != 0 {
                        vif.irq = false;
                        vif.regs[0] &= !0x3f00
                    }
                }
                if w.is_some() && ix == 3 {
                    vif.regs[0] &= !(1 << 6);
                }
                let Some(r) = vif.regs.get_mut(ix) else {
                    return Some(0);
                };
                if let Some(v) = w {
                    match ix {
                        // Only the FIFO direction of VIF1 is writable.
                        0 if i == 1 => *r = *r & !(1 << 23) | v & 1 << 23,
                        0 | 1 => (),
                        _ => *r = v,
                    }
                }
                let value = *r;
                match (i, ix) {
                    (_, 0) => self.vif_status(i),
                    // VIF0 only exposes the low eight bits of NUM.
                    (0, 6) => value & 255,
                    _ => value,
                }
            }
            0x4000..=0x5fff => {
                if write.is_some() {
                    self.sync_vu1();
                    for i in 0..(n / 4).max(1) {
                        let port = at as usize >> 12 & 1;
                        let word = (v >> (32 * i)) as u32;
                        let vif = &mut self.vif[port];
                        if vif.stalled() || vif.pending() || vif.direct_blocked(&self.gif) {
                            if !vif.enqueue(port, word) {
                                emu_common::probe::gap("VIF-FIFO-full", port as u32);
                            }
                        } else {
                            self.vif_word(port, word);
                        }
                    }
                } else if at >= 0x5000 {
                    return Some(self.gs.download() as u128 | ((self.gs.download() as u128) << 64));
                }
                0
            }
            0x6000..=0x6fff => {
                if write.is_some() {
                    self.gif.enqueue(v);
                }
                0
            }
            0x7000..=0x700f => return Some(self.ipu.pop().unwrap_or(0)),
            0x7010..=0x701f => {
                self.ipu.push(v);
                0
            }
            0x8000..=0xe06f => {
                let value = self.dmac.reg(at, w);
                if at == 0x9000 && self.predicting() && w.is_some_and(|v| v & 0x101 == 0x101) {
                    self.predict_vu1(true);
                }
                value
            }
            0xf000 => {
                if let Some(v) = w {
                    self.regs.stat &= !v
                }
                self.regs.stat
            }
            0xf010 => {
                if let Some(v) = w {
                    self.regs.mask ^= v & 32767
                }
                self.regs.mask
            }
            0xf180 => {
                if let Some(v) = w
                    && super::debug_env("OBELISK_PS2_TRACE")
                {
                    // ps2-debug: the EE kernel's debug console.
                    eprint!("{}", (v as u8) as char);
                }
                0
            }
            0xf200..=0xf27f => {
                if let Some(v) = w {
                    self.iop.sif.write(id & 7, v, false)
                }
                self.iop.sif.read(id & 7, false)
            }
            0xf430 => {
                if let Some(v) = w {
                    self.regs.mch = v & 0x7fff_ffff;
                    if v >> 16 & 4095 == 0x21 && v >> 6 & 15 == 1 && self.regs.rdram_data & 128 == 0
                    {
                        self.regs.device = 0
                    }
                }
                // The memory controller completes each command synchronously.
                0
            }
            0xf440 if write.is_some() => {
                self.regs.rdram_data = v as u32;
                0
            }
            0xf440 if self.regs.mch >> 6 & 15 != 0 => 0,
            0xf440 => match self.regs.mch >> 16 & 4095 {
                0x21 if self.regs.device < 2 => {
                    self.regs.device += 1;
                    31
                }
                0x23 => 0xd0d,
                0x24 => 0x90,
                0x40 => self.regs.mch & 31,
                _ => 0,
            },
            0xf520 | 0xf590 => self.dmac.enable(w),
            _ => {
                emu_common::probe::register(addr, w.is_some());
                0
            }
        };
        Some(value as u128)
    }
}
impl EeBus for Board {
    #[inline(always)]
    fn guards(&self) -> [u64; 2] {
        self.guards.pages()
    }
    fn has_code(&self, a: u32) -> bool {
        (a as usize) < super::RAM_SIZE
    }
    #[inline(always)]
    fn code(&self, a: u32) -> u32 {
        const LAST: usize = super::RAM_SIZE - 4;
        let word = &self.ram.as_slice()[a as usize & LAST..];
        u32::from_le_bytes(*word.first_chunk().unwrap())
    }
    #[inline(always)]
    fn local_page(&mut self, base: usize) -> Option<&mut [u8; 4096]> {
        // The mask spares a second comparison.
        const LAST: usize = super::RAM_SIZE - 4096;
        if base < super::RAM_SIZE {
            self.ram.as_mut_slice()[base & LAST..].first_chunk_mut()
        } else {
            self.scratch
                .as_mut_slice()
                .get_mut(base.checked_sub(0x70000000)?..)?
                .first_chunk_mut()
        }
    }
    #[inline(always)]
    fn plain(&self, a: u32) -> Option<u32> {
        if (a as usize) < super::RAM_SIZE {
            let at = a as usize;
            return Some(u32::from_le_bytes(
                *self.ram.as_slice()[at..].first_chunk()?,
            ));
        }
        self.mapped_word(a)
    }
    #[inline(always)]
    fn local_ram(&self, a: u32, n: usize) -> bool {
        // Naturally aligned accesses cannot straddle the ends of the
        // apertures or a quadword that DMA is about to use. Retire
        // conflicting accesses at their own bus boundaries.
        debug_assert_eq!(a as usize & (n - 1), 0);
        matches!(a, 0..=0x1ffffff | 0x70000000..=0x70003fff) && self.guards.load(a)
    }
    #[inline(always)]
    fn local_store(&self, a: u32, n: usize) -> bool {
        debug_assert_eq!(a as usize & (n - 1), 0);
        matches!(a, 0..=0x1ffffff | 0x70000000..=0x70003fff) && self.guards.store(a)
    }
    fn fetch_page(&self, a: u32) -> bool {
        self.guards.fetch(a)
    }
    fn vu0_window(&self) -> u32 {
        self.vu0_window
    }
    fn vu0_at(&mut self, elapsed: u32, launch: bool) -> Option<&mut Vu0> {
        if !self.vu0.running && !launch {
            // It stays idle until VIF0 gets a grant.
            return (elapsed < self.vu0_window).then_some(&mut self.vu0);
        }
        // VIF0 and INT_VU0 follow the end of a program.
        if self.vu0_window != u32::MAX || self.regs.mask & 64 != 0 || self.lockstep() {
            return None;
        }
        self.clock_vu0(elapsed - self.vu0_done);
        self.vu0_done = elapsed;
        Some(&mut self.vu0)
    }
    fn vu0_wait(&mut self, w: u32, limit: u32) -> u32 {
        // QMTC2.I and CTC2.I also resume at an M bit, which a run to the
        // end of the program would pass.
        let step = if matches!(w >> 21 & 31, 5 | 6) {
            1
        } else {
            limit
        };
        let mut n = 0;
        while n < limit && self.vu0.interlocked(w) {
            n += self.clock_vu0(step.min(limit - n));
        }
        self.vu0_done += n;
        n
    }
    fn kernel(&self) -> bool {
        // These traces come from the scheduler.
        self.rom.is_some()
            && !self.lockstep()
            && !super::debug_env("OBELISK_PS2_SYSCALL")
            && !super::debug_env("OBELISK_PS2_EXCEPTION")
    }
    fn unseen(&self, elapsed: u32) -> u32 {
        // No request can reach the core earlier. A finished channel changes
        // the condition of BC0 at once.
        let lines = if elapsed <= IRQ_LATENCY {
            0
        } else {
            self.unseen
        };
        lines | u32::from(elapsed >= self.exact) << 2
    }
    fn wait_grant(&mut self, ticks: u32, pages: u64, samples: &[(u32, u32)]) -> u32 {
        self.wait_devices(ticks, pages, samples)
    }
    fn wait_word(&self, a: u32) -> Option<u32> {
        match a {
            // Stable status registers have no read-to-clear effects. PATH1
            // can change these two between bus grants, and the end of a
            // program in VU0 goes unnoticed.
            0x10003020 | 0x12001000 if self.kick.is_some() || self.vu1_running() => None,
            0x10003800 if self.vu0.running => None,
            0x10003020 => Some(self.gif.status()),
            0x12001000 => Some(self.gs.csr as u32),
            0x10003800 => Some(self.vif_status(0)),
            0x10003c00 => Some(self.vif_status(1)),
            0x1000f000 => Some(self.regs.stat),
            0x1000f200..=0x1000f270 if a & 15 == 0 => {
                Some(self.iop.sif.read(a as usize >> 4 & 7, false))
            }
            _ => self.burst_word(a, 0),
        }
    }
    fn burst_store(&mut self, a: u32, value: u32, elapsed: u32) -> bool {
        if self.lockstep() {
            return false;
        }
        match a {
            0x10008000..=0x1000d430 => self.dmac.setup_word(a & 65535, value),
            0x1000e010 => self.dmac.acknowledge_idle(value),
            0x1000e020 => self.dmac.select_completions(value),
            // Only acknowledge masked sources at the start of a grant.
            // Even a masked edge could have arrived in elapsed cycles.
            0x1000f000 if elapsed == 0 && value & self.regs.mask == 0 => {
                self.regs.stat &= !value;
                true
            }
            _ => false,
        }
    }
    fn solo_store(&mut self, a: u32, value: u32) -> bool {
        // The board has reached this instruction. Only allow aligned
        // DMA and interrupt registers, which cannot observe pending
        // timer increments before the next scheduled edge.
        !self.lockstep()
            && a & 15 == 0
            && matches!(a, 0x10008000..=0x1000e060 | 0x1000f000 | 0x1000f010)
            && self.store(a, 4, value.into())
    }
    fn burst_word(&self, a: u32, elapsed: u32) -> Option<u32> {
        // Idle-channel setup writes are immediately visible to EE reads
        // and prevent loop reuse. Active channels still require a grant.
        if (0x10008000..=0x1000e010).contains(&a)
            && (elapsed < self.exact || self.dmac.settled(a & 65535))
        {
            return self.dmac.poll(a & 65535);
        }
        self.polled.set(true);
        None
    }
    fn poll_word(&self, a: u32) -> Option<u32> {
        if self.exact != u32::MAX {
            // The loop keeps this sample beyond the first bus grant.
            return match self.burst_word(a, self.exact) {
                None if self.guards.load(a) => self.plain(a),
                value => value,
            };
        }
        match a {
            0x10003020 => Some(self.gif.status()),
            0x10003800 => Some(self.vif_status(0)),
            0x10003c00 => Some(self.vif_status(1)),
            0x10008000..=0x1000e010 => self.burst_word(a, 0),
            // A burst can start VU0, which reports an error here.
            0x1000f000 if self.vu0.running => None,
            0x1000f000 => Some(self.regs.stat),
            0x1000f010 => Some(self.regs.mask),
            0x1000f200..=0x1000f270 if a & 15 == 0 => {
                Some(self.iop.sif.read(a as usize >> 4 & 7, false))
            }
            0x12001000 => Some(self.gs.csr as u32),
            _ => self.plain(a),
        }
    }
    #[inline(always)]
    fn load(&mut self, a: u32, n: usize) -> Option<u128> {
        if (a as usize) < super::RAM_SIZE {
            Self::read_bytes(&self.ram.as_slice()[a as usize..], n)
        } else {
            self.mapped_load(a, n)
        }
    }
    #[inline(always)]
    fn store(&mut self, addr: u32, n: usize, v: u128) -> bool {
        if (addr as usize) < super::RAM_SIZE {
            Self::write_bytes(&mut self.ram.as_mut_slice()[addr as usize..], n, v)
        } else {
            self.mapped_store(addr, n, v)
        }
    }
    fn vu0(&mut self) -> Option<&mut Vu0> {
        Some(&mut self.vu0)
    }
    fn condition(&self) -> bool {
        self.dmac.condition()
    }
    fn vu1_entry(&self) -> u16 {
        self.vu1.entry()
    }
    fn start_vu1(&mut self, entry: u16) {
        // The EE may restart a stopped VU1. A write during Run
        // changes neither the execution address nor CMSAR1.
        if !self.vu1_running() {
            self.vu1.start_at_entry(entry);
        }
    }
    fn vu1_control(&self, register: usize) -> u32 {
        if register == 29 && self.vu1_running() {
            // Do not reveal a halt beyond the current guest cycle.
            1
        } else {
            self.vu1.control(register)
        }
    }
    fn write_vu1_fbrst(&mut self, value: u32) {
        self.sync_vu1();
        self.vu1.set_control(28, value);
    }
    fn vu1_busy(&self) -> bool {
        self.vu1_running()
    }
    fn syscall(&mut self, cpu: &mut Cpu) -> bool {
        self.elf_syscall(cpu)
    }
}

#[test]
fn rdram_enumeration_and_iop_device_aperture() {
    let mut m = super::Machine::new(None, 0x14).unwrap();
    let b = &mut m.board;
    let command = 0x1000f430;
    let data = 0x1000f440;
    for value in [0, 128, 0] {
        assert!(b.store(data, 4, value));
        assert!(b.store(command, 4, 0x80210040));
        assert_eq!(b.load(command, 4), Some(0));
        assert!(b.store(command, 4, 0x80210000));
        let id = if value == 0 { 31 } else { 0 };
        assert_eq!(b.load(data, 4), Some(id));
        assert_eq!(b.load(data, 4), Some(id));
        assert_eq!(b.load(data, 4), Some(0));
    }
    assert_eq!(b.load(0x1f40200f, 1), Some(0x14));
    assert!(b.store(0x1f402016, 1, 3));
    assert_eq!(b.iop.io(0x1f402018, None), 3);
    assert_eq!(b.load(0x1f402018, 1), Some(6));
}

#[test]
fn ee_stores_reach_the_iop_sif_port_with_iop_semantics() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // libkernel clears SIF_CTRL bit 5 through the IOP port before an IOP reboot.
    b.iop.sif.write(4, 0x20, true);
    assert_eq!(b.load(0x1d000040, 4), Some(0xf000_0022));
    assert!(b.store(0x1d000040, 4, 0x20));
    assert_eq!(b.load(0x1d000040, 4), Some(0xf000_0002));
    assert_eq!(b.load(0x1000f240, 4), Some(0xf000_0102));
    // The IOP sets SMFLG through its port and the EE clears it through its own.
    assert!(b.store(0x1d000030, 4, 0x10000));
    assert_eq!(b.load(0x1000f230, 4), Some(0x10000));
    assert!(b.store(0x1000f230, 4, 0x10000));
    assert_eq!(b.load(0x1d000030, 4), Some(0));
    // Narrow stores across the SBUS keep the rest of an IOP register.
    assert!(b.store(0x1f8010c4, 4, 0x0001_0010));
    assert!(b.store(0x1f8010c6, 2, 0x20));
    assert_eq!(b.load(0x1f8010c4, 4), Some(0x0020_0010));
}

#[test]
fn wait_samples_do_not_extend_ordinary_mmio_bursts() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let status = [0x10003020, 0x10003800, 0x10003c00, 0x12001000];
    // A single LW must yield even if this register is stable enough
    // to be sampled by a proven periodic read-only loop.
    assert!(b.store(0, 4, 0x8c220000)); // LW v0, 0(at)
    for addr in status {
        assert!(b.wait_word(addr).is_some());
        assert_eq!(b.burst_word(addr, 0), None);
        let mut cpu = Cpu::new(0);
        cpu.gpr[1] = u128::from(addr);
        assert_eq!(cpu.run_plain_until_scalar(b, 8), 0);
        assert_eq!(cpu.pc, 0);
    }
    // PATH1 moves GIF_STAT and CSR between grants.
    b.kick = Some(0);
    assert_eq!(b.wait_word(0x10003020), None);
    assert_eq!(b.wait_word(0x12001000), None);
    b.kick = None;
    b.vu1.running = true;
    assert_eq!(b.wait_word(0x10003020), None);
    assert_eq!(b.wait_word(0x12001000), None);
    // The end of a program shows in the status of its VIF.
    assert!(b.wait_word(0x10003800).is_some());
    b.vu0.running = true;
    assert_eq!(b.wait_word(0x10003800), None);
}

#[test]
fn a_burst_polls_nothing_that_a_running_vu0_can_change() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let watched = [0x1000f000, 0x11000000, 0x11004000, 0x11007ffc];
    for running in [false, true, false] {
        b.vu0.running = running;
        for a in watched {
            assert_eq!(b.poll_word(a).is_none(), running, "{a:x}");
        }
        assert!(b.poll_word(0x11008000).is_some());
        assert!(b.poll_word(0x1000f010).is_some());
    }
}

#[test]
fn plain_fetch_uses_live_ram_and_observes_the_end_of_each_aperture() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for end in [0x02000000, 0x70004000, 0x11010000, 0x1c200000] {
        for n in [1, 2, 4, 8, 16] {
            let addr = end - n as u32;
            let value = 0x123456789abcdef0_0fedcba987654321 >> ((16 - n) * 8);
            assert!(b.store(addr, n, value));
            assert_eq!(b.load(addr, n), Some(value));
            if n > 1 {
                assert!(!b.store(addr + 1, n, 0));
                assert_eq!(b.load(addr + 1, n), None);
                assert_eq!(b.load(addr, n), Some(value));
            }
        }
        assert_eq!(b.plain(end - 4), Some(0x12345678));
        assert_eq!(b.plain(end - 3), None);
        assert!(b.store(end - 2, 2, 0xface));
        assert_eq!(b.plain(end - 4), Some(0xface5678));
    }
    b.vu1.running = true;
    assert_eq!(b.plain(0x1100fffc), None);
    assert_eq!(b.load(0x1100fffc, 4), Some(0xface5678));
    assert_eq!(b.plain(0x01fffffc), Some(0xface5678));
}

#[test]
fn decoded_pages_observe_live_stores_alignment_and_dma_guards() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    // SW r2,4(r0) replaces the next ADDIU after its decode slot is warm.
    assert!(b.store(4, 4, 0x24030001));
    let mut cpu = Cpu::new(4);
    assert_eq!(cpu.run_plain_until_scalar(b, 1), 1);
    assert_eq!(cpu.gpr[3], 1);
    assert!(b.store(0, 4, 0xac020004));
    cpu = Cpu::new(0);
    cpu.gpr[2] = 0x24030002;
    assert_eq!(cpu.run_plain_until_scalar(b, 2), 2);
    assert_eq!(cpu.gpr[3], 2);
    for (base, off) in [(0x1000u32, 4088), (0x70003000, 4088)] {
        for (store, load) in [
            (40u32, 32u32),
            (40, 36),
            (41, 33),
            (41, 37),
            (43, 35),
            (43, 39),
            (63, 55),
            (57, 49),
        ] {
            assert!(b.store(0, 4, u128::from(store << 26 | 1 << 21 | 2 << 16)));
            assert!(b.store(4, 4, u128::from(load << 26 | 1 << 21 | 3 << 16)));
            cpu = Cpu::new(0);
            cpu.gpr[1] = u128::from(base + off);
            cpu.gpr[2] = 0x12345678_f0f0aab5;
            // LWC1 and SWC1 preserve even a payload that arithmetic flushes.
            cpu.fpr[2] = 0x80001234;
            cpu.gpr[3] = 1 << 100;
            assert_eq!(cpu.run_plain_until_scalar(b, 2), 2);
            let value = match load {
                32 => 0xffffffffffffffb5,
                36 => 0xb5,
                33 => 0xffffffffffffaab5,
                37 => 0xaab5,
                35 => 0xfffffffff0f0aab5,
                39 => 0xf0f0aab5,
                55 => 0x12345678f0f0aab5,
                _ => 0,
            };
            if load == 49 {
                assert_eq!(cpu.fpr[3], 0x80001234);
                assert_eq!(cpu.gpr[3], 1 << 100);
            } else {
                assert_eq!(cpu.gpr[3], 1 << 100 | value);
                assert_eq!(cpu.fpr[3], 0);
            }
            for bad in [base + off + 1, base + off] {
                if store == 40 && bad != base + off {
                    continue; // Every byte address is aligned.
                }
                cpu = Cpu::new(0);
                cpu.gpr[1] = bad.into();
                if bad == base + off {
                    // DMA reads this quadword at a later grant.
                    assert!(b.guards.add(bad & !15, 16, false));
                }
                assert_eq!(cpu.run_plain_until_scalar(b, 2), 0);
                assert_eq!(cpu.pc, 0);
                b.guards.clear();
            }
        }
    }
}

#[test]
fn cmsar1_writes_end_bursts_and_launch_the_second_micro_unit() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let mut cpu = Cpu::new(0);
    let launch = 0x48c1f800; // CTC2 r1, CMSAR1
    let read = 0x4842f800; // CFC2 r2, CMSAR1
    cpu.gpr[1] = 0x10007;
    assert!(b.store(0, 4, launch));
    assert!(b.store(4, 4, read));
    assert_eq!(cpu.run_plain_until_scalar(b, 2), 0);
    cpu.step(b);
    assert!(b.vu1_busy());
    assert_eq!(b.vu1.pc, 7);
    assert!(!b.vu0.running);
    b.vu1.pc = 8;
    cpu.step(b);
    assert_eq!(cpu.gpr[2], 7);
}

#[test]
fn unpack_num_exposes_the_ninth_bit_only_on_vif1() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for (n, addr, expected) in [(0, 0x10003860, 0), (1, 0x10003c60, 256)] {
        b.vif_word(n, 0x62000000);
        assert_eq!(b.load(addr, 4), Some(expected));
        b.vif_word(n, 0);
        assert_eq!(b.load(addr, 4), Some(252));
    }
}

#[test]
fn feedback_write_uses_the_beam_with_no_host_scanout() {
    let mut m = super::Machine::new(None, 0).unwrap();
    m.board.regs.exit = true;
    let mut left = m.begin_field();
    let gs = 0x12000000;
    let fb = gpu_hal::gs::Surface {
        base: 32,
        width: 1,
        format: 0,
    };
    let b = &mut m.board;
    b.io(gs + 0x1010, Some(0x6f00), 8);
    b.io(gs + 0xb0, Some(32 | 1 << 14 | 1 << 20 | 1 << 22), 8);
    b.io(gs + 0xc0, Some(40 << 12), 8);
    b.io(gs + 0xe0, Some(0x56789a), 8);
    b.io(gs + 0xd0, Some(1), 8);
    assert!(m.run_budget(&mut left).is_none());
    assert_eq!(m.board.gs.csr & 16, 0);
    left = m.begin_field();
    m.board.io(gs + 0xd0, Some(0), 8); // Complete the current field.
    assert!(m.run_budget(&mut left).is_none());
    assert_eq!(m.board.gs.csr & 16, 16);
    assert_eq!(m.board.regs.stat & 1, 1);
    assert_eq!(m.board.gs.read(fb, 0, 0), 0x56789a);
    m.board.io(gs + 0x1000, Some(16), 8);
    left = m.begin_field();
    assert!(m.run_budget(&mut left).is_none());
    assert_eq!(m.board.gs.csr & 16, 0);
}

#[test]
fn feedback_resumes_the_pending_row_and_cancels_on_flush_or_reset() {
    use emu_common::state::{State, Stream};
    let mut m = super::Machine::new(None, 0).unwrap();
    let legacy = super::scheduler::snapshot(&mut m);
    m.board.gs.display[13] = 1;
    m.begin_field();
    m.board.regs.feedback_line = 41;
    // Stopping at the next field should not cancel this one.
    m.board.io(0x120000d0, Some(0), 8);
    let partial = super::scheduler::snapshot(&mut m);
    m.board.io(0x12001000, Some(256), 8);
    assert_eq!(m.board.regs.feedback_line, 0);
    m.state(&mut Stream::Read(&partial)).unwrap();
    assert_eq!(m.board.regs.feedback_line, 41);
    assert_eq!(m.board.gs.display[13], 0);
    m.state(&mut Stream::Read(&legacy)).unwrap();
    assert_eq!(m.board.regs.feedback_line, 0);
    m.board.io(0x120000d0, Some(1), 8);
    m.begin_field();
    m.board.io(0x12001000, Some(512), 8);
    assert_eq!(m.board.regs.feedback_line, 0);
    m.begin_field();
    assert_eq!(m.board.regs.feedback_line, 0);
}

#[test]
fn fbrst_reads_the_enables_of_both_units_and_resets_them_independently() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    let mut cpu = Cpu::new(0);
    let write = 0x48c1e000; // CTC2 r1, FBRST
    let read = 0x4842e000; // CFC2 r2, FBRST
    let status = 0x4843e800; // CFC2 r3, VPU-STAT
    let launch = 0x48c4f800; // CTC2 r4, CMSAR1
    for (i, word) in [
        write, read, status, launch, status, launch, write, read, status,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(b.store(4 * i as u32, 4, word));
    }
    cpu.gpr[1] = 0x0508;
    assert_eq!(cpu.run_plain_until_scalar(b, 2), 0);
    cpu.step(b);
    assert_eq!(cpu.run_plain_until_scalar(b, 2), 0);
    cpu.step(b);
    cpu.step(b);
    assert_eq!((cpu.gpr[2], cpu.gpr[3]), (0x0408, 0x0800));
    cpu.gpr[4] = 7;
    cpu.step(b);
    cpu.step(b);
    assert_eq!(cpu.gpr[3], 0x0100);
    cpu.gpr[4] = 9;
    cpu.step(b); // Already running
    assert_eq!((b.vu1.entry(), b.vu1.pc), (7, 7));
    cpu.gpr[1] = 0x0e09;
    cpu.step(b);
    cpu.step(b);
    cpu.step(b);
    assert_eq!((cpu.gpr[2], cpu.gpr[3]), (8, 8));
    assert_eq!(b.regs.stat & 0xc0, 0);
}

#[test]
fn fbrst_holds_a_vif_launch_until_an_ee_restart_or_reset() {
    let mut m = super::Machine::new(None, 0).unwrap();
    let b = &mut m.board;
    for n in 0..2 {
        let mut cpu = Cpu::new(0);
        assert!(b.store(0, 4, 0x48c1e000));
        cpu.gpr[1] = 1 << (8 * n);
        cpu.step(b);
        b.vif_word(n, 0x14000007);
        assert!(b.vif_blocked(n));
        assert!(b.vif[n].launching());
        assert!(!b.service_vif());
        cpu.pc = 0;
        cpu.gpr[1] = 2 << (8 * n);
        cpu.step(b);
        assert!(b.service_vif());
        assert!(!b.vif[n].launching());
        if n == 0 {
            assert_eq!(b.vu0.pc, 7);
        } else {
            assert_eq!(b.vu1.pc, 7);
        }
    }
}
