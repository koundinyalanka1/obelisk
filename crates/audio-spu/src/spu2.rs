//! SPU2 registers are byte offsets from 1f900000. The voice decoder,
//! interpolation history and ADSR clock are shared with the original SPU.
use super::reverb::Effect;
use super::{EnvelopeClock, SAMPLE_TICKS, Voice, clock_noise};
use emu_common::state::{InvalidState, Result, State, Stream};

#[derive(Default)]
struct SpuCore {
    voices: [Voice; 24],
    active: u32,
    noise: u16,
    timer: i32,
    auto_pos: usize,
    auto_words: usize,
    auto_write: usize,
    // Two lanes per voice followed by two for the master. The mask is
    // derived from VOL/MVOL. Only changing gains need work each sample.
    sweeps: u64,
}
emu_common::state_fields!(SpuCore,voices,active,noise,timer,auto_pos,auto_words,auto_write;
 |c| c.active<1<<24 && c.auto_pos<512 && c.auto_words<=1024 && c.auto_write<1024 && c.timer>=-16);

pub struct Spu2 {
    ram: Box<[u16]>,
    regs: [u16; 1024],
    cores: [SpuCore; 2],
    volume_clocks: [[EnvelopeClock; 50]; 2],
    effects: [Effect; 2],
    ticks: u32,
    capture: usize,
    irq: bool,
    samples: [[i16; 2]; 1024],
    len: usize,
}
impl State for Spu2 {
    fn state(&mut self, s: &mut Stream<'_>) -> Result {
        s.words(&mut self.ram)?;
        self.regs.state(s)?;
        self.cores.state(s)?;
        // Older snapshots put the sub-sample clock here (always < 768).
        const VOLUME_STATE: u32 = u32::from_le_bytes(*b"VOL2");
        const EFFECT_STATE: u32 = u32::from_le_bytes(*b"EFX2");
        let mut tag = EFFECT_STATE;
        tag.state(s)?;
        if tag == EFFECT_STATE {
            self.effects.state(s)?;
        } else {
            // Snapshots predating reverb have no delayed input or tail.
            self.effects = Default::default();
        }
        if matches!(tag, VOLUME_STATE | EFFECT_STATE) {
            self.volume_clocks.state(s)?;
            self.ticks.state(s)?;
        } else {
            self.ticks = tag;
            self.volume_clocks = [[EnvelopeClock::default(); 50]; 2];
        }
        if s.reading() {
            for c in 0..2 {
                self.cores[c].sweeps = 0;
                for lane in 0..50 {
                    self.set_gain(c, lane);
                }
            }
        }
        self.capture.state(s)?;
        self.irq.state(s)?;
        self.samples.state(s)?;
        self.len.state(s)?;
        if self.len > 1024 || self.ticks >= SAMPLE_TICKS || self.capture >= 1024 {
            return Err(InvalidState);
        }
        Ok(())
    }
}
impl Spu2 {
    pub fn new() -> Option<Self> {
        let mut ram = Vec::new();
        ram.try_reserve_exact(1 << 20).ok()?;
        ram.resize(1 << 20, 0);
        Some(Self {
            ram: ram.into_boxed_slice(),
            regs: [0; 1024],
            cores: Default::default(),
            effects: Default::default(),
            volume_clocks: [[EnvelopeClock::default(); 50]; 2],
            ticks: 0,
            capture: 0,
            irq: false,
            samples: [[0; 2]; 1024],
            len: 0,
        })
    }
    pub fn reset(&mut self) {
        self.ram.fill(0);
        self.regs.fill(0);
        self.cores = Default::default();
        self.effects = Default::default();
        self.volume_clocks = [[EnvelopeClock::default(); 50]; 2];
        self.ticks = 0;
        self.capture = 0;
        self.irq = false;
        self.len = 0;
        self.samples.fill([0; 2]);
    }
    fn address(&self, at: usize) -> usize {
        ((self.regs[at / 2] as usize & 15) << 16) | self.regs[at / 2 + 1] as usize
    }
    fn set_address(&mut self, at: usize, v: usize) {
        self.regs[at / 2] = (v >> 16) as u16 & 15;
        self.regs[at / 2 + 1] = v as u16
    }
    /// Either core can watch any word of the shared sound RAM.
    #[inline]
    pub fn irq_watch(&self) -> bool {
        (self.regs[0x19a / 2] | self.regs[0x59a / 2]) & 64 != 0
    }
    #[inline]
    fn check(&mut self, addr: usize) {
        if !self.irq_watch() {
            return;
        }
        for base in [0, 0x400] {
            if self.regs[(base + 0x19a) / 2] & 64 != 0 && self.address(base + 0x19c) == addr {
                self.irq = true;
                self.regs[0x7c2 / 2] |= 4 << (base / 1024)
            }
        }
    }
    pub fn take_irq(&mut self) -> bool {
        core::mem::take(&mut self.irq)
    }
    pub fn read(&mut self, at: usize) -> u16 {
        let at = at & 2046;
        if at & 1023 == 0x1ac {
            let tsa = (at & 1024) + 0x1a8;
            let addr = self.address(tsa);
            self.check(addr);
            self.set_address(tsa, addr + 1);
            return self.ram[addr];
        }
        self.regs[at / 2]
    }
    fn gain_registers(c: usize, lane: usize) -> (usize, usize) {
        if lane < 48 {
            let control = c * 512 + lane / 2 * 8 + lane % 2;
            (control, control + 6)
        } else {
            let control = 0x760 / 2 + c * 20 + lane - 48;
            (control, control + 8)
        }
    }
    fn set_gain(&mut self, c: usize, lane: usize) {
        let (control, current) = Self::gain_registers(c, lane);
        let value = self.regs[control];
        if value & 0x8000 == 0 {
            self.regs[current] = value << 1;
            self.cores[c].sweeps &= !(1 << lane);
            self.volume_clocks[c][lane] = EnvelopeClock::default();
        } else {
            self.cores[c].sweeps |= 1 << lane;
        }
    }
    fn clock_gains(&mut self, c: usize) {
        let mut pending = self.cores[c].sweeps;
        while pending != 0 {
            let lane = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let (control, current) = Self::gain_registers(c, lane);
            self.regs[current] = self.volume_clocks[c][lane]
                .sweep(self.regs[control], self.regs[current] as i16)
                as u16;
        }
    }
    pub fn write(&mut self, at: usize, val: u16) {
        let at = at & 2046;
        let c = at / 1024;
        let base = c * 1024;
        // VOLX and MVOLX are readback registers.
        if (at - base < 0x180 && at & 15 >= 12) || matches!(at, 0x770 | 0x772 | 0x798 | 0x79a) {
            return;
        }
        self.regs[at / 2] = val;
        if matches!(at, 0x760 | 0x762 | 0x788 | 0x78a) {
            self.set_gain(usize::from(at >= 0x788), 48 + (at & 2) / 2);
        }
        match at & 1023 {
            offset @ 0..0x180 if offset & 15 < 4 => {
                self.set_gain(c, offset / 16 * 2 + (offset & 2) / 2)
            }
            0x2e0 | 0x2e2 | 0x33c => self.effects[c].restart(),
            0x1a0..=0x1a6 => {
                for n in 0..16 {
                    let id = n + 8 * (at & 2);
                    if id >= 24 || val & (1 << n) == 0 {
                        continue;
                    }
                    let v = (base + 16 * id) / 2;
                    let mut regs = [0; 8];
                    let addr = self.address(base + 0x1c0 + id * 12) & !7;
                    let voice = &mut self.cores[c].voices[id];
                    if at & 4 == 0 {
                        voice.key_on(&mut regs);
                        voice.set_address(addr);
                        self.cores[c].active |= 1 << id;
                        self.regs[v + 5] = 0;
                        self.regs[(base + 0x340) / 2 + id / 16] &= !(1 << (id % 16));
                    } else {
                        voice.key_off()
                    }
                }
            }
            0x1ac => {
                let addr = self.address(base + 0x1a8);
                self.ram[addr] = val;
                self.check(addr);
                self.set_address(base + 0x1a8, addr + 1);
            }
            0x1b0 if val & (1 << c) == 0 => {
                // Disabling AutoDMA retires this core's two input halves.
                // A subsequent stream starts at the first block and can
                // immediately request both halves from its own DMA address.
                let core = &mut self.cores[c];
                core.auto_pos = 0;
                core.auto_words = 0;
                core.auto_write = 0;
            }
            0x19a if val & 64 == 0 => self.regs[0x7c2 / 2] &= !(4 << c),
            _ => (),
        }
    }
    /// Acknowledge either IOP DMA channel through its own STATX.
    pub fn dma_active(&mut self, core: usize, active: bool) {
        let stat = &mut self.regs[(0x344 + 0x400 * (core & 1)) / 2];
        *stat = (*stat & !0x480) | if active { 0x400 } else { 0x80 };
    }
    /// AutoDMA requests the next block of 256 left and 256 right samples
    /// only once half of its two-block buffer has played out. This paces
    /// the IOP channel, and its completion interrupt, at the output rate.
    pub fn dma_ready(&self, core: usize) -> bool {
        let c = core & 1;
        let auto = &self.cores[c];
        self.regs[(c * 1024 + 0x1b0) / 2] & (1 << c) == 0
            || !auto.auto_write.is_multiple_of(512)
            || auto.auto_words <= 512
    }
    pub fn dma_write(&mut self, core: usize, value: u32) {
        let c = core & 1;
        let base = c * 1024;
        for v in [value as u16, (value >> 16) as u16] {
            if self.regs[(base + 0x1b0) / 2] & (1 << c) == 0 {
                self.write(base + 0x1ac, v);
                continue;
            }
            let core = &mut self.cores[c];
            let pos = core.auto_write;
            let addr = 0x2000 + c * 0x400 + (pos & 255) + ((pos & 256) << 1) + ((pos & 512) >> 1);
            self.ram[addr] = v;
            core.auto_words = (core.auto_words + 1).min(1024);
            core.auto_write = (pos + 1) % 1024;
            self.check(addr);
        }
    }
    // SPU2 Overview, sections 2.5 and 2.7. Each core has a separate
    // work area, and either IRQ address can match an access by either core.
    fn effect(&mut self, c: usize, send: [i32; 2]) -> [i16; 2] {
        let at = 0x2e0 + c * 0x400;
        let start = self.address(at);
        // EEA specifies the last 64K-word bank, inclusive.
        let end = (usize::from(self.regs[(at + 0x5c) / 2] & 15) + 1) << 16;
        if start >= end {
            return [0; 2];
        }
        let irq_words = [0, 0x400].map(|base| {
            let addr = self.address(base + 0x19c);
            (self.regs[(base + 0x19a) / 2] & 64 != 0 && (start..end).contains(&addr))
                .then(|| addr - start)
        });
        let coeff = (0x774 + 40 * c) / 2;
        let (out, irq) = self.effects[c].sample(
            &mut self.ram[start..end],
            &self.regs[at / 2 + 2..at / 2 + 46],
            &self.regs[coeff..coeff + 10],
            send,
            irq_words,
        );
        if irq != 0 {
            self.irq = true;
            self.regs[0x7c2 / 2] |= u16::from(irq) << 2;
        }
        out
    }
    #[cfg(test)]
    fn mix(&mut self, c: usize, external: [i16; 2]) -> [i16; 2] {
        self.mix_sample(c, external, true)
    }
    fn mix_sample(&mut self, c: usize, external: [i16; 2], publish: bool) -> [i16; 2] {
        self.clock_gains(c);
        let base = c * 1024;
        let ctrl = self.regs[(base + 0x19a) / 2];
        let core = &mut self.cores[c];
        clock_noise(&mut core.noise, &mut core.timer, ctrl);
        let mut sum = [0i32; 2];
        let mut wet = [0i32; 2];
        let mut taps = [0i16; 2];
        let mut pending = if ctrl & 0x8000 != 0 { core.active } else { 0 };
        let mut prev = (usize::MAX, 0);
        while pending != 0 {
            let id = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let at = (base + 16 * id) / 2;
            let bit = 1 << (id % 16);
            let enabled = |r: usize| self.regs[(base + r) / 2 + id / 16] & bit != 0;
            let noise = enabled(0x184).then_some(self.cores[c].noise as i16);
            let pm = (enabled(0x180) && prev.0 == id).then_some(prev.1);
            let dry = [enabled(0x188), enabled(0x190)];
            let effect = [enabled(0x18c), enabled(0x194)];
            let mut regs = [
                0,
                0,
                self.regs[at + 2],
                0,
                self.regs[at + 3],
                self.regs[at + 4],
                self.regs[at + 5],
                0,
            ];
            let loop_at = base + 0x1c4 + 12 * id;
            let voice = &mut self.cores[c].voices[id];
            let (sample, end, block) = voice.render(&self.ram, &mut regs, pm, noise);
            if matches!(id, 1 | 3) {
                taps[id / 2] = sample;
            }
            prev = (id + 1, sample);
            if voice.inactive() {
                self.cores[c].active &= !(1 << id)
            }
            self.regs[at + 5] = regs[6];
            if let Some(addr) = block {
                if self.ram[addr] & 0x400 != 0 {
                    self.set_address(loop_at, addr)
                }
                self.check(addr);
                self.check(addr + 4)
            }
            if end {
                self.regs[(base + 0x340) / 2 + id / 16] |= bit;
                let addr = self.address(loop_at);
                self.cores[c].voices[id].set_address(addr);
            }
            // NAX is only externally visible after the block. A stopped
            // voice leaves the active set and needs its final write now.
            if publish || self.cores[c].active & (1 << id) == 0 {
                self.set_address(loop_at + 4, self.cores[c].voices[id].address());
            }
            for l in 0..2 {
                let scaled = (sample as i32 * self.regs[at + 6 + l] as i16 as i32) >> 15;
                if dry[l] {
                    sum[l] += scaled;
                }
                if effect[l] {
                    wet[l] += scaled;
                }
            }
        }
        let mmix = self.regs[(base + 0x198) / 2];
        let master = (0x760 + 40 * c) / 2;
        let pos = self.cores[c].auto_pos;
        let auto = self.cores[c].auto_words >= 2;
        if auto {
            self.cores[c].auto_words -= 2;
            self.cores[c].auto_pos = (pos + 1) % 512
        }
        let mut out = [0; 2];
        for l in 0..2 {
            // Sound RAM uses word addresses. Each voice tap and mix bus
            // has its own 512-sample ring, readable by DMA before master
            // volume is applied, even when the output is muted.
            let lane = c * 0x800 + l * 0x200 + (self.capture & 511);
            for (offset, value) in [
                (0x400, taps[l]),
                (0x1000, sum[l].clamp(-32768, 32767) as i16),
                (0x1400, wet[l].clamp(-32768, 32767) as i16),
            ] {
                self.ram[lane + offset] = value as u16;
                self.check(lane + offset);
            }
            // MMIX routes each source separately to the dry sum and
            // the effect input. Capture above sees the unrouted voices.
            if mmix & (0x800 >> l) == 0 {
                sum[l] = 0
            }
            if mmix & (0x200 >> l) == 0 {
                wet[l] = 0;
            }
            let ext = (external[l] as i32 * self.regs[master + 4 + l] as i16 as i32) >> 15;
            if mmix & (8 >> l) != 0 {
                sum[l] += ext;
            }
            if mmix & (2 >> l) != 0 {
                wet[l] += ext;
            }
            if auto {
                let input = (self.ram[0x2000 + c * 1024 + l * 512 + pos] as i16 as i32
                    * self.regs[master + 6 + l] as i16 as i32)
                    >> 15;
                if mmix & (128 >> l) != 0 {
                    sum[l] += input;
                }
                if mmix & (32 >> l) != 0 {
                    wet[l] += input;
                }
            }
        }
        // Apply the signed return volumes before the master gains.
        if ctrl & 0x8080 == 0x8080 {
            let effect = self.effect(c, wet);
            for l in 0..2 {
                sum[l] +=
                    (i32::from(effect[l]) * i32::from(self.regs[master + 2 + l] as i16)) >> 15;
            }
        }
        for l in 0..2 {
            let lane = c * 0x800 + l * 0x200 + (self.capture & 511);
            out[l] = ((sum[l].clamp(-32768, 32767) * self.regs[master + 8 + l] as i16 as i32) >> 15)
                as i16;
            if c == 0 {
                self.ram[0x800 + lane] = out[l] as u16;
                self.check(0x800 + lane);
            }
        }
        out
    }
    /// IOP clocks until mixing can next access sound RAM or raise an IRQ.
    pub fn ticks_to_sample(&self) -> u32 {
        SAMPLE_TICKS - self.ticks
    }
    pub fn advance(&mut self, ticks: u32) {
        let elapsed = self.ticks as u64 + ticks as u64;
        self.ticks = (elapsed % SAMPLE_TICKS as u64) as u32;
        let count = elapsed / SAMPLE_TICKS as u64;
        for i in 0..count {
            let first = self.mix_sample(0, [0; 2], i + 1 == count);
            let sample = self.mix_sample(1, first, i + 1 == count);
            self.capture = (self.capture + 1) % 512;
            if self.len < 1024 {
                self.samples[self.len] = sample;
                self.len += 1
            }
        }
    }
    #[cfg(feature = "ps2-debug")]
    pub fn debug_active(&self, c: usize) -> u32 {
        self.cores[c].active
    }
    #[cfg(feature = "ps2-debug")]
    pub fn debug_capture(&self) -> usize {
        self.capture
    }
    /// Words queued for a core's AutoDMA, for `ps2-debug` inspection.
    #[cfg(feature = "ps2-debug")]
    pub fn debug_auto_words(&self, c: usize) -> usize {
        self.cores[c].auto_words
    }
    pub fn drain_audio(&mut self, out: &mut [[i16; 2]]) -> usize {
        let n = out.len().min(self.len);
        out[..n].copy_from_slice(&self.samples[..n]);
        self.samples.copy_within(n..self.len, 0);
        self.len -= n;
        n
    }
}

#[test]
fn voice_and_master_sweeps_are_sample_clocked_independent_and_restorable() {
    let mut spu = Spu2::new().unwrap();
    spu.write(0x572, 0x3fff); // Core 1, voice 23, right
    spu.write(0x570, 0x4000);
    spu.write(0x760, 0x1000);
    spu.write(0x788, 0x2000);
    spu.write(0x57e, 0); // VOLXR is read-only
    assert_eq!(spu.read(0x57e), 0x7ffe);
    spu.write(0x572, 0xa030); // subtract 8 every other sample
    spu.write(0x760, 0x8030);
    spu.advance(SAMPLE_TICKS);
    assert_eq!(spu.read(0x57e), 0x7ffe);
    assert_eq!(spu.read(0x770), 0x2000);
    let mut state = vec![0; 3 << 20];
    spu.state(&mut Stream::Write(&mut state)).unwrap();
    spu.reset();
    spu.state(&mut Stream::Read(&state)).unwrap();
    spu.advance(SAMPLE_TICKS);
    assert_eq!(spu.read(0x57e), 0x7ff6);
    assert_eq!(spu.read(0x57c), 0x8000);
    assert_eq!(spu.read(0x770), 0x2007);
    assert_eq!(spu.read(0x798), 0x4000);
    spu.write(0x572, 0);
    spu.advance(SAMPLE_TICKS * 2);
    assert_eq!(spu.read(0x57e), 0);
}

#[test]
fn shared_high_address_voice_cascades_and_latches_irq() {
    let mut spu = Spu2::new().unwrap();
    for (reg, value) in [
        (0x1a8, 8),
        (0x1aa, 0x10),
        (0x1c0, 8),
        (0x1c2, 0x10),
        (0x59c, 8),
        (0x59e, 0x10),
        (0x19a, 0x8000),
        (0x59a, 0x8040),
        (0x188, 1),
        (0x190, 1),
        (0x198, 0xc00),
        (0x598, 12),
        (0, 0x3fff),
        (2, 0x3fff),
        (4, 0x1000),
        (0x760, 0x3fff),
        (0x762, 0x3fff),
        (0x788, 0x3fff),
        (0x78a, 0x3fff),
        (0x790, 0x7fff),
        (0x792, 0x7fff),
    ] {
        spu.write(reg, value)
    }
    spu.dma_write(0, 0x11110700);
    for _ in 0..3 {
        spu.dma_write(0, 0x11111111)
    }
    assert!(spu.take_irq());
    spu.write(0x1a0, 1);
    spu.advance(767);
    assert_eq!(spu.len, 0);
    spu.advance(1 + 768 * 31);
    assert!(spu.take_irq());
    assert_eq!(spu.len, 32);
    assert!(spu.samples[..32].iter().any(|v| v[0] != 0 && v[0] == v[1]));
    assert!(spu.ram[2048..2080].iter().any(|&v| v != 0));
}

#[test]
fn all_voices_progress_in_both_banks_at_the_sample_boundary() {
    let mut spu = Spu2::new().unwrap();
    for base in [0, 0x400] {
        spu.write(base + 0x19a, 0x8000);
        spu.write(base + 0x1a8, 8);
        spu.write(base + 0x1aa, base as u16);
        for id in 0..24 {
            let addr = base + id * 8;
            spu.write(base + 0x1c0 + id * 12, 8);
            spu.write(base + 0x1c2 + id * 12, addr as u16);
            spu.write(base + 4 + id * 16, 0x1000);
            spu.write(base + 0x1ac, 0x0700);
            for _ in 1..8 {
                spu.write(base + 0x1ac, 0x1111);
            }
        }
        spu.write(base + 0x1a0, 0xffff);
        spu.write(base + 0x1a2, 0xff);
    }
    spu.advance(768 * 64 - 1);
    assert_eq!(spu.len, 63);
    spu.advance(1);
    assert_eq!(spu.len, 64);
    for (n, core) in spu.cores.iter().enumerate() {
        assert_eq!(core.active, 0xffffff);
        let base = 0x400 * n;
        for id in 0..24 {
            assert_ne!(spu.regs[(base + id * 16 + 10) / 2], 0);
            assert_eq!(spu.address(base + 0x1c4 + id * 12), 0x80000 + base + id * 8);
        }
    }
}

#[test]
fn auto_dma_requests_a_block_once_half_the_buffer_has_played() {
    let mut spu = Spu2::new().unwrap();
    spu.write(0x1b0, 1);
    assert!(spu.dma_ready(0));
    for _ in 0..512 {
        assert!(spu.dma_ready(0));
        spu.dma_write(0, 0);
    }
    assert!(!spu.dma_ready(0));
    // Core 1 has no AutoDMA, so its channel streams to the transfer address.
    assert!(spu.dma_ready(1));
    spu.advance(255 * SAMPLE_TICKS);
    assert!(!spu.dma_ready(0));
    spu.advance(SAMPLE_TICKS);
    assert!(spu.dma_ready(0));
    spu.dma_write(0, 0);
    // A block that has started is never held back.
    spu.advance(SAMPLE_TICKS * 8);
    assert!(spu.dma_ready(0));
}

#[test]
fn auto_dma_stereo_blocks_and_capture_wrap_without_crossing_cores() {
    let mut spu = Spu2::new().unwrap();
    for c in 0..2 {
        let base = 0x400 * c;
        let master = 0x760 + 40 * c;
        spu.write(base + 0x1b0, 1 << c);
        spu.write(base + 0x198, 0xc0);
        for offset in [0, 2] {
            spu.write(master + offset, 0x3fff);
            spu.write(master + 12 + offset, 0x7fff);
        }
        for block in 1..=4 {
            let value = (4 * c + block) as u32 * 100;
            for _ in 0..128 {
                spu.dma_write(c, value | value << 16);
            }
        }
    }
    spu.advance(512 * 768);
    assert_eq!(spu.samples[0], [498, 598]);
    assert_eq!(spu.samples[256], [698, 798]);
    for (c, core) in spu.cores.iter().enumerate() {
        assert_eq!((core.auto_pos, core.auto_write, core.auto_words), (0, 0, 0));
        for (offset, expected) in [(0, 100), (512, 200), (256, 300), (768, 400)] {
            assert_eq!(
                spu.ram[0x2000 + c * 1024 + offset],
                expected + 400 * c as u16
            );
            if c == 0 {
                assert_eq!(spu.ram[0x800 + offset], expected - 2);
            }
        }
    }
    spu.advance(768);
    assert_eq!(spu.capture, 1);
    assert_eq!(spu.ram[0x800], 0);
    assert_eq!(spu.ram[0x801], 98);
}

#[test]
fn sound_ram_captures_voice_and_mix_buses_even_with_muted_output() {
    let mut spu = Spu2::new().unwrap();
    // Core 1 voice 1, dry left and wet right. Leave both masters muted.
    for (addr, value) in [
        (0x59a, 0xbf40), // fast noise clock and IRQ enable
        (0x59e, 0x1808),
        (0x584, 2),
        (0x588, 2),
        (0x594, 2),
        (0x410, 0x3fff),
        (0x412, 0x3fff),
        (0x5a0, 2),
    ] {
        spu.write(addr, value);
    }
    spu.advance(8 * SAMPLE_TICKS);
    assert!(!spu.take_irq());
    spu.advance(24 * SAMPLE_TICKS);
    assert!(spu.take_irq());
    assert_eq!(spu.samples[..32], [[0; 2]; 32]);
    spu.write(0x5aa, 0x1800);
    let mut changed = false;
    for index in 0..32 {
        let left = spu.read(0x5ac);
        changed |= left != 0;
        assert_eq!(left, spu.ram[0x1e00 + index]);
        assert_eq!(spu.ram[0x1a00 + index], 0);
        assert_eq!(spu.ram[0x1c00 + index], 0);
        assert_eq!(spu.ram[0x1000 + index], 0);
    }
    assert!(changed);
    assert!(spu.ram[0xc00..0xc20].iter().any(|&v| v != 0));
}

#[test]
fn stopping_auto_dma_discards_only_the_selected_stream() {
    let mut spu = Spu2::new().unwrap();
    for c in 0..2 {
        spu.write(0x1b0 + 1024 * c, 1 << c);
        for _ in 0..512 {
            spu.dma_write(c, 0xfeedfeed);
        }
    }
    spu.advance(8 * SAMPLE_TICKS);
    spu.write(0x1b0, 0);
    spu.write(0x1b0, 1);
    assert!(spu.dma_ready(0));
    assert!(!spu.dma_ready(1));
    spu.dma_write(0, 0x12345678);
    assert_eq!(spu.cores[0].auto_words, 2);
    assert_eq!(spu.cores[0].auto_pos, 0);
    assert_eq!(spu.ram[0x2000], 0x5678);
    assert_eq!(spu.ram[0x2400], 0xfeed);
}

#[test]
fn reverb_filters_only_the_routed_channel_and_restores_the_tail() {
    let mut spu = Spu2::new().unwrap();
    // Core 1. Feed external left to the effect only, with unity IIR,
    // one comb tap, and near-unity all-pass coefficients. Wrap all
    // offsets into the last 1024 words of bank 12.
    let base = 0xcfc00;
    spu.set_address(0x6e0, base);
    spu.write(0x73c, 12);
    spu.write(0x59a, 0x8080);
    spu.write(0x598, 2);
    for side in [0, 2] {
        spu.write(0x788 + side, 0x3fff);
        spu.write(0x78c + side, 0x7fff);
        spu.write(0x790 + side, 0x7fff);
    }
    for k in [0, 1, 6, 7, 8, 9] {
        spu.write(0x79c + 2 * k, 0x7fff);
    }
    for (offset, address) in [
        (0x0c, 16),
        (0x10, 528),
        (0x14, 16),
        (0x18, 528),
        (0x2c, 260),
        (0x30, 772),
        (0x4c, 96),
        (0x50, 608),
        (0x54, 160),
        (0x58, 672),
    ] {
        spu.set_address(0x6e0 + offset, address);
    }
    // Both cores can watch the same effect write through IRQA.
    spu.set_address(0x19c, base + 16);
    spu.set_address(0x59c, base + 16);
    spu.write(0x19a, 0x40);
    spu.write(0x59a, 0x80c0);
    spu.ram[base - 1] = 0x3210;
    spu.ram[base + 1024] = 0x9876;
    // Route the same impulse from AutoDMA on a second machine.
    // Neither route should leak the impulse into direct playback.
    let mut state = vec![0; 3 << 20];
    spu.state(&mut Stream::Write(&mut state)).unwrap();
    let mut auto = Spu2::new().unwrap();
    auto.state(&mut Stream::Read(&state)).unwrap();
    auto.write(0x598, 0x20);
    auto.write(0x794, 0x7fff);
    auto.write(0x5b0, 2);
    auto.dma_write(1, 16000);
    assert_eq!(auto.mix(1, [0; 2]), [0; 2]);
    assert_eq!(spu.mix(1, [16000, 16000]), [0; 2]);
    assert!(spu.take_irq());
    assert_eq!(spu.read(0x7c2) & 12, 12);
    for _ in 1..23 {
        assert_eq!(spu.mix(1, [0; 2]), auto.mix(1, [0; 2]));
    }
    spu.state(&mut Stream::Write(&mut state)).unwrap();
    let mut loaded = Spu2::new().unwrap();
    loaded.state(&mut Stream::Read(&state)).unwrap();
    let mut peak = 0;
    for _ in 23..2200 {
        let pair = spu.mix(1, [0; 2]);
        assert_eq!(pair, loaded.mix(1, [0; 2]));
        assert_eq!(pair, auto.mix(1, [0; 2]));
        assert_eq!(pair[1], 0);
        peak = peak.max(pair[0].unsigned_abs());
    }
    assert!(peak > 1000);
    assert_eq!(spu.ram, loaded.ram);
    assert_eq!((spu.ram[base - 1], spu.ram[base + 1024]), (0x3210, 0x9876));
}

#[test]
fn reverb_uses_full_word_offsets_and_the_selected_core_bank() {
    let mut spu = Spu2::new().unwrap();
    // Identical feedback network with SPU offsets measured in units of
    // four words and SPU2 offsets already expressed in words.
    let mut reference = super::Reverb::default();
    let mut ram = vec![0u16; super::RAM_WORDS];
    let mut registers = [0u16; 32];
    let mut rng = 31u32;
    for value in &mut registers {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        *value = (rng >> 16) as u16;
    }
    let base = 0x40000;
    spu.set_address(0x2e0, base);
    spu.write(0x33c, 7);
    for (i, &value) in registers.iter().enumerate() {
        match i {
            0..=1 => spu.set_address(0x2e4 + i * 4, usize::from(value) * 4),
            2..=9 => spu.write(0x774 + (i - 2) * 2, value),
            10..=29 => spu.set_address(0x2ec + (i - 10) * 4, usize::from(value) * 4),
            _ => spu.write(0x784 + (i - 30) * 2, value),
        }
    }
    for (i, v) in ram.iter_mut().enumerate() {
        *v = (i as u16).wrapping_mul(7919);
    }
    spu.ram[base..base + ram.len()].copy_from_slice(&ram);
    for i in 0..256 {
        let send = [i * 123 - 16400, 7000 - i * 50];
        let expected = reference.sample(&mut ram, &registers, send, true, None).0;
        assert_eq!(spu.effect(0, send), expected);
    }
    assert_eq!(&spu.ram[base..base + ram.len()], ram.as_slice());
    assert!(
        spu.ram[..base]
            .iter()
            .chain(&spu.ram[base + ram.len()..])
            .all(|&v| v == 0)
    );
}

#[test]
fn reverb_bounds_and_disable_are_independent_of_dry_input() {
    let mut spu = Spu2::new().unwrap();
    spu.set_address(0x6e0, 0xd0000);
    spu.write(0x73c, 12); // invalid range
    spu.write(0x598, 0xf);
    spu.write(0x59a, 0x8080);
    for offset in [0, 2] {
        spu.write(0x788 + offset, 0x2000);
        spu.write(0x78c + offset, 0x4000);
        spu.write(0x790 + offset, 0x4000);
    }
    spu.ram[0xd0000] = 0x2345;
    for _ in 0..64 {
        assert_eq!(spu.mix(1, [2000, -2000]), [500, -500]);
    }
    spu.write(0x73c, 13);
    spu.write(0x59a, 0x8000);
    for _ in 0..64 {
        assert_eq!(spu.mix(1, [2000, -2000]), [500, -500]);
    }
    assert_eq!(spu.ram[0xd0000], 0x2345);
}

#[test]
fn effect_reads_signal_the_other_core_only_when_enabled() {
    let mut spu = Spu2::new().unwrap();
    let start = 0x3ff00;
    spu.set_address(0x2e0, start);
    spu.write(0x33c, 3);
    // This comb tap is read without writing the same word.
    spu.set_address(0x2f4, 0x48);
    spu.set_address(0x59c, start + 0x48);
    spu.write(0x59a, 0x40);
    spu.write(0x19a, 0x8000);
    spu.mix(0, [0; 2]);
    assert!(!spu.take_irq());
    spu.write(0x19a, 0x8080);
    spu.mix(0, [0; 2]);
    assert!(spu.take_irq());
    assert_eq!(spu.read(0x7c2) & 12, 8);
}

#[test]
fn batched_voice_addresses_and_pcm_match_single_samples() {
    use emu_common::state::{State, Stream};
    let snapshot = |batched: bool| {
        let mut s = Spu2::new().unwrap();
        for base in [0, 0x400] {
            s.write(base + 0x19a, 0x8000);
            s.write(base + 0x1c2, 0x4000);
            s.write(base + 4, 0x3fff);
            s.write(base + 0x1a0, 1);
        }
        for size in [1, 8, 16, 30, 32, 63, 64] {
            if batched {
                s.advance(SAMPLE_TICKS * size)
            } else {
                for _ in 0..size {
                    s.advance(SAMPLE_TICKS);
                }
            }
        }
        let mut bytes = vec![0; 3 << 20];
        s.state(&mut Stream::Write(&mut bytes)).unwrap();
        bytes
    };
    assert!(snapshot(true) == snapshot(false));
}
