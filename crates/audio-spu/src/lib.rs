//! PS1 sound processor. Register offsets are bytes from 0x1f801c00.

mod spu2;
pub use spu2::Spu2;
mod adpcm;
pub use adpcm::AdpcmFilter;
mod envelope;
use envelope::EnvelopeClock;
mod gaussian;
mod reverb;
use reverb::Reverb;
mod voice;
use voice::Voice;

const RAM_WORDS: usize = 256 * 1024;
const FIFO_SIZE: usize = 32;
const SAMPLE_TICKS: u32 = 768;
// Provisional sound RAM service time in system clocks per halfword.
const TRANSFER_TICKS: u32 = 24;
const CONTROL: usize = 0x1aa / 2;
const RAM_CONTROL: usize = 0x1ac / 2;
const IRQ_ADDRESS: usize = 0x1a4 / 2;
const IRQ_ENABLE: u16 = 0x8040;
const STATUS: usize = 0x1ae / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedTransfer;

#[derive(Default)]
struct Fifo {
    words: [u16; FIFO_SIZE],
    head: usize,
    len: usize,
}

impl Fifo {
    fn push(&mut self, value: u16) {
        if self.len < FIFO_SIZE {
            self.words[(self.head + self.len) % FIFO_SIZE] = value;
            self.len += 1;
        }
    }

    fn pop(&mut self) -> u16 {
        debug_assert!(self.len > 0);
        let word = self.words[self.head];
        self.head = (self.head + 1) % FIFO_SIZE;
        self.len -= 1;
        word
    }
}

pub struct Spu {
    ram: Box<[u16]>,
    regs: [u16; 0x280 / 2],
    fifo: Fifo,
    // Halfword index, independent of the readable transfer-start register.
    cursor: usize,
    applied: u16,
    control_pending: bool,
    manual_left: usize,
    transfer_ticks: u32,
    sample_ticks: u32,
    capture_pos: usize,
    irq: bool,
    irq_edge: bool,
    status_override: Option<u16>,
    voices: [Voice; 24],
    active_voices: u32,
    reverb: Reverb,
    volume_clocks: [EnvelopeClock; 50],
    active_volumes: u64,
    key_on: u32,
    key_off: u32,
    noise_timer: i32,
    noise: u16,
    samples: [[i16; 2]; 1024],
    read_sample: usize,
    num_samples: usize,
}

impl Spu {
    pub fn new() -> Option<Self> {
        let mut words = Vec::new();
        words.try_reserve_exact(RAM_WORDS).ok()?;
        words.resize(RAM_WORDS, 0);
        Some(Self {
            ram: words.into_boxed_slice(),
            regs: [0; 0x280 / 2],
            fifo: Fifo::default(),
            cursor: 0,
            applied: 0,
            control_pending: false,
            manual_left: 0,
            transfer_ticks: 0,
            sample_ticks: 0,
            capture_pos: 0,
            irq: false,
            irq_edge: false,
            status_override: None,
            voices: [Voice::default(); 24],
            active_voices: 0,
            reverb: Reverb::default(),
            volume_clocks: [EnvelopeClock::default(); 50],
            active_volumes: 0,
            key_on: 0,
            key_off: 0,
            noise_timer: 0,
            noise: 0,
            samples: [[0; 2]; 1024],
            read_sample: 0,
            num_samples: 0,
        })
    }

    pub fn reset(&mut self) {
        self.ram.fill(0);
        self.regs.fill(0);
        self.fifo = Fifo::default();
        self.cursor = 0;
        self.applied = 0;
        self.control_pending = false;
        self.manual_left = 0;
        self.transfer_ticks = 0;
        self.sample_ticks = 0;
        self.capture_pos = 0;
        self.irq = false;
        self.irq_edge = false;
        self.status_override = None;
        self.voices.fill(Voice::default());
        self.active_voices = 0;
        self.reverb = Reverb::default();
        self.volume_clocks.fill(EnvelopeClock::default());
        self.active_volumes = 0;
        self.key_on = 0;
        self.key_off = 0;
        self.noise_timer = 0;
        self.noise = 0;
        self.read_sample = 0;
        self.num_samples = 0;
    }

    fn mode(&self) -> u16 {
        self.applied >> 4
    }

    fn transferring(&self) -> bool {
        match self.mode() {
            1 => self.manual_left != 0,
            2 => self.fifo.len != 0,
            3 => self.fifo.len != FIFO_SIZE,
            _ => false,
        }
    }

    /// DREQ starts a block on an empty write FIFO or a full read FIFO. Once
    /// started, a block only needs space or data for its next word.
    pub fn dma_ready(&self, to_spu: bool, start: bool) -> bool {
        match (self.mode(), to_spu) {
            (2, true) => self.fifo.len <= if start { 0 } else { FIFO_SIZE - 2 },
            (3, false) => self.fifo.len >= if start { FIFO_SIZE } else { 2 },
            _ => false,
        }
    }

    /// Words that can move before a FIFO boundary or the next service tick.
    pub fn dma_window(&self, to_spu: bool) -> u32 {
        let available = match (self.mode(), to_spu) {
            (2, true) => FIFO_SIZE - self.fifo.len,
            (3, false) => self.fifo.len,
            _ => 0,
        };
        (available as u32 / 2).min(TRANSFER_TICKS - self.transfer_ticks)
    }

    pub fn dma_write(&mut self, word: u32) -> Result<(), UnsupportedTransfer> {
        if !self.dma_ready(true, false) {
            return Err(UnsupportedTransfer);
        }
        self.fifo.push(word as u16);
        self.fifo.push((word >> 16) as u16);
        Ok(())
    }

    pub fn dma_read(&mut self) -> Result<u32, UnsupportedTransfer> {
        if !self.dma_ready(false, false) {
            return Err(UnsupportedTransfer);
        }
        let lo = self.fifo.pop();
        Ok(u32::from(lo) | (u32::from(self.fifo.pop()) << 16))
    }

    fn status(&self) -> u16 {
        // SCPH-5501 02CNT: 02a0 for DMA write, 01b0 for DMA read.
        let request = if self.dma_ready(true, true) {
            0x280
        } else if self.dma_ready(false, true) {
            0x180
        } else {
            0
        };
        self.applied
            | request
            | (u16::from(self.irq) << 6)
            | (u16::from(self.transferring()) << 10)
            | (u16::from(self.capture_pos >= 256 && self.capture_enabled()) << 11)
    }

    pub fn read16(&self, offset: usize) -> u16 {
        let reg = offset / 2;
        if reg == STATUS {
            self.status_override.unwrap_or_else(|| self.status())
        } else {
            self.regs.get(reg).copied().unwrap_or(0xffff)
        }
    }

    pub fn write16(&mut self, offset: usize, value: u16) -> Result<(), UnsupportedTransfer> {
        let reg = offset / 2;
        if reg >= self.regs.len() {
            return Ok(());
        }
        // Only retail 512 KiB addressing is modeled. Software can probe
        // RAM_CTRL by write/readback while transfers are stopped.
        if (reg == CONTROL && value & 0x30 != 0 && self.regs[RAM_CONTROL] & 14 != 4)
            || (reg == RAM_CONTROL && value & 14 != 4 && self.regs[CONTROL] & 0x30 != 0)
        {
            return Err(UnsupportedTransfer);
        }
        self.regs[reg] = value;
        match offset {
            0x1a2 => self.reverb.set_base(value),
            0x1a6 => self.cursor = usize::from(value) * 4,
            0x1a8 => self.fifo.push(value),
            0x1aa => {
                self.control_pending = true;
                if value & IRQ_ENABLE != IRQ_ENABLE {
                    self.irq = false;
                }
            }
            0x1ae => self.status_override = Some(value),
            0x188 | 0x18a => {
                self.regs[reg + 10] &= !value;
                self.key_on |= u32::from(value) << ((offset & 2) * 8);
            }
            0x18c | 0x18e => self.key_off |= u32::from(value) << ((offset & 2) * 8),
            0x180 | 0x182 => self.active_volumes |= 1 << (48 + (offset - 0x180) / 2),
            0..0x180 if offset % 16 < 4 => {
                self.active_volumes |= 1 << (offset / 16 * 2 + (offset % 16) / 2)
            }
            _ => {}
        }
        Ok(())
    }

    fn clock_volumes(&mut self) {
        let mut pending = self.active_volumes;
        while pending != 0 {
            let index = pending.trailing_zeros() as usize;
            let bit = 1u64 << index;
            pending &= !bit;
            let (control, current) = if index < 48 {
                (8 * (index / 2) + index % 2, 0x200 / 2 + index)
            } else {
                (0x180 / 2 + index - 48, 0x1b8 / 2 + index - 48)
            };
            let value = self.regs[control];
            if value & 0x8000 == 0 {
                self.regs[current] = value << 1;
                self.active_volumes &= !bit;
                self.volume_clocks[index] = EnvelopeClock::default();
            } else {
                self.regs[current] =
                    self.volume_clocks[index].sweep(value, self.regs[current] as i16) as u16;
            }
        }
    }

    fn apply_control(&mut self) {
        let old = self.mode();
        self.applied = self.regs[CONTROL] & 0x3f;
        let mode = self.mode();
        if mode != old {
            // Aborting DMA discards pending data or prefetched read words.
            if old >= 2 {
                self.fifo = Fifo::default();
            }
            self.transfer_ticks = 0;
        }
        self.manual_left = if mode == 1 { self.fifo.len } else { 0 };
        self.control_pending = false;
    }

    fn check_irq(&mut self, word: usize) {
        if !self.irq
            && self.regs[CONTROL] & IRQ_ENABLE == IRQ_ENABLE
            && word == usize::from(self.regs[IRQ_ADDRESS]) * 4
        {
            self.irq = true;
            self.irq_edge = true;
        }
    }

    fn transfer(&mut self) {
        let mode = self.mode();
        match mode {
            1 | 2 => {
                self.ram[self.cursor] = self.fifo.pop();
                if mode == 1 {
                    self.manual_left -= 1;
                }
            }
            3 => self.fifo.push(self.ram[self.cursor]),
            _ => unreachable!(),
        }
        self.cursor = (self.cursor + 1) % RAM_WORDS;
        // 10IRQ: manual write/DMA read latch even when the transfer ends
        // immediately before IRQA. DMA writes over IRQA did not latch.
        if mode != 2 {
            self.check_irq(self.cursor);
        }
    }

    fn capture_enabled(&self) -> bool {
        matches!(self.regs[RAM_CONTROL] & 14, 4 | 8)
    }

    /// Drains interleaved stereo PCM at 44.1 kHz. A stopped guest produces
    /// silence for any remaining samples in the frontend's field.
    pub fn drain_audio(&mut self, out: &mut [[i16; 2]]) {
        let count = out.len().min(self.num_samples);
        let first = count.min(self.samples.len() - self.read_sample);
        out[..first].copy_from_slice(&self.samples[self.read_sample..self.read_sample + first]);
        out[first..count].copy_from_slice(&self.samples[..count - first]);
        self.read_sample = (self.read_sample + count) % self.samples.len();
        self.num_samples -= count;
        out[count..].fill([0; 2]);
    }

    fn mix_voices(&mut self, capture: &mut [u16; 4], send: &mut [i32; 2]) -> [i32; 2] {
        let control = self.regs[CONTROL];
        // The sample clock consumes KON/KOFF even with the voice engine off.
        let key_on = core::mem::take(&mut self.key_on);
        let key_off = core::mem::take(&mut self.key_off);
        if control & 0x8000 == 0 {
            self.active_voices = 0;
            for (voice, regs) in self.voices.iter_mut().zip(self.regs.as_chunks_mut::<8>().0) {
                voice.stop(regs);
            }
            return [0; 2];
        }
        clock_noise(&mut self.noise, &mut self.noise_timer, control);
        let mut sum = [0i32; 2];
        let mut previous = 0;
        self.active_voices |= key_on & 0x00ff_ffff;
        let mut pending = self.active_voices;
        let mut next = 0;
        while pending != 0 {
            let n = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            // Pitch modulation takes the immediately preceding voice only.
            if n != next {
                previous = 0;
            }
            next = n + 1;
            let half = n / 16;
            let bit = 1 << (n % 16);
            let voice = &mut self.voices[n];
            if key_off & (1 << n) != 0 {
                voice.key_off();
            }
            if key_on & (1 << n) != 0 {
                voice.key_on(&mut self.regs[8 * n..8 * n + 8]);
            }
            let modulation = (n != 0 && self.regs[0x190 / 2 + half] & bit != 0).then_some(previous);
            let noise = (self.regs[0x194 / 2 + half] & bit != 0).then_some(self.noise as i16);
            let regs = &mut self.regs[8 * n..8 * n + 8];
            let (sample, end, fetched) = voice.render(&self.ram, regs, modulation, noise);
            if voice.inactive() {
                self.active_voices &= !(1 << n);
            }
            previous = sample;
            if end {
                self.regs[0x19c / 2 + half] |= bit;
            }
            if let Some(word) = fetched {
                self.check_irq(word);
                self.check_irq(word + 4);
            }
            if n == 1 || n == 3 {
                capture[2 + n / 2] = sample as u16;
            }
            for (channel, acc) in sum.iter_mut().enumerate() {
                let volume = self.regs[0x200 / 2 + n * 2 + channel] as i16;
                let amplitude = (i32::from(sample) * i32::from(volume)) >> 15;
                *acc += amplitude;
                if self.regs[0x198 / 2 + half] & bit != 0 {
                    send[channel] += amplitude;
                }
            }
        }
        if control & 0x4000 == 0 {
            *send = [0; 2];
            return [0; 2];
        }
        sum
    }

    fn sample(&mut self, cd: [i16; 2]) {
        self.status_override = None;
        if self.control_pending {
            self.apply_control();
        }
        self.clock_volumes();
        let mut capture = [cd[0] as u16, cd[1] as u16, 0, 0];
        let mut send = [0; 2];
        let mut sum = self.mix_voices(&mut capture, &mut send);
        if self.applied & 1 != 0 {
            for ch in 0..2 {
                let volume = self.regs[0x1b0 / 2 + ch] as i16;
                let disc = (i32::from(cd[ch]) * i32::from(volume)) >> 15;
                sum[ch] += disc;
                if self.applied & 4 != 0 {
                    send[ch] += disc;
                }
            }
        }
        if self.regs[RAM_CONTROL] & 12 != 0 {
            let control = self.regs[CONTROL];
            let irq_word = (control & IRQ_ENABLE == IRQ_ENABLE && !self.irq)
                .then(|| usize::from(self.regs[IRQ_ADDRESS]) * 4);
            let (wet, irq) = self.reverb.sample(
                &mut self.ram,
                &self.regs[0x1c0 / 2..0x200 / 2],
                send,
                control & 0x80 != 0,
                irq_word,
            );
            if irq {
                self.irq = true;
                self.irq_edge = true;
            }
            for ch in 0..2 {
                let gain = self.regs[0x184 / 2 + ch] as i16;
                sum[ch] += (i32::from(wet[ch]) * i32::from(gain)) >> 15;
            }
        }
        let sample = core::array::from_fn(|ch| {
            let volume = self.regs[0x1b8 / 2 + ch] as i16;
            ((sum[ch].clamp(-32768, 32767) * i32::from(volume)) >> 15) as i16
        });
        let write = (self.read_sample + self.num_samples) % self.samples.len();
        self.samples[write] = sample;
        if self.num_samples == self.samples.len() {
            self.read_sample = (self.read_sample + 1) % self.samples.len();
        } else {
            self.num_samples += 1;
        }
        if self.capture_enabled() {
            for (i, value) in capture.into_iter().enumerate() {
                let word = i * 512 + self.capture_pos;
                self.ram[word] = value;
                self.check_irq(word);
            }
            self.capture_pos = (self.capture_pos + 1) % 512;
        }
    }

    pub fn advance(&mut self, ticks: u32) {
        self.advance_with_cd(ticks, || [0; 2]);
    }

    pub fn ticks_to_event(&self) -> u32 {
        if self.irq_edge {
            return 1;
        }
        let sample = SAMPLE_TICKS - self.sample_ticks;
        if self.transferring() {
            sample.min(TRANSFER_TICKS - self.transfer_ticks)
        } else if self.control_pending
            || (!self.irq && self.regs[CONTROL] & IRQ_ENABLE == IRQ_ENABLE)
        {
            sample
        } else {
            u32::MAX
        }
    }

    pub fn advance_with_cd(&mut self, mut ticks: u32, mut cd: impl FnMut() -> [i16; 2]) {
        while ticks != 0 {
            let busy = self.transferring();
            if !busy && !self.control_pending {
                // No sample can start a FIFO transfer until the next control write.
                let elapsed = u64::from(self.sample_ticks) + u64::from(ticks);
                self.sample_ticks = (elapsed % u64::from(SAMPLE_TICKS)) as u32;
                for _ in 0..elapsed / u64::from(SAMPLE_TICKS) {
                    self.sample(cd());
                }
                return;
            }
            let mut step = ticks.min(SAMPLE_TICKS - self.sample_ticks);
            if busy {
                step = step.min(TRANSFER_TICKS - self.transfer_ticks);
            }
            ticks -= step;
            if busy {
                self.transfer_ticks += step;
                if self.transfer_ticks == TRANSFER_TICKS {
                    self.transfer_ticks = 0;
                    self.transfer();
                }
            }
            self.sample_ticks += step;
            if self.sample_ticks == SAMPLE_TICKS {
                self.sample_ticks = 0;
                self.sample(cd());
            }
        }
    }

    pub fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.irq_edge)
    }
}

#[cfg(test)]
mod tests;

emu_common::state_fields!(Fifo, words, head, len ; |s| s.head < FIFO_SIZE && s.len <= FIFO_SIZE);

impl emu_common::state::State for Spu {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.regs.state(stream)?;
        self.fifo.state(stream)?;
        self.cursor.state(stream)?;
        self.applied.state(stream)?;
        self.control_pending.state(stream)?;
        self.manual_left.state(stream)?;
        self.transfer_ticks.state(stream)?;
        self.sample_ticks.state(stream)?;
        self.capture_pos.state(stream)?;
        self.irq.state(stream)?;
        self.irq_edge.state(stream)?;
        self.status_override.state(stream)?;
        self.voices.state(stream)?;
        if stream.reading() {
            self.active_voices = self
                .voices
                .iter()
                .enumerate()
                .fold(0, |mask, (n, v)| mask | (u32::from(!v.inactive()) << n));
        }
        self.reverb.state(stream)?;
        self.volume_clocks.state(stream)?;
        self.active_volumes.state(stream)?;
        self.key_on.state(stream)?;
        self.key_off.state(stream)?;
        self.noise_timer.state(stream)?;
        self.noise.state(stream)?;
        self.samples.state(stream)?;
        self.read_sample.state(stream)?;
        self.num_samples.state(stream)?;
        stream.words(&mut self.ram)?;
        if stream.reading()
            && !(self.cursor < RAM_WORDS
                && self.voices.iter().all(|v| v.address() < RAM_WORDS)
                && self.manual_left <= FIFO_SIZE
                && self.transfer_ticks < TRANSFER_TICKS
                && self.sample_ticks < SAMPLE_TICKS
                && self.capture_pos < 512
                && self.read_sample < self.samples.len()
                && self.num_samples <= self.samples.len()
                && self.active_volumes >> 50 == 0)
        {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}

fn clock_noise(noise: &mut u16, timer: &mut i32, control: u16) {
    *timer -= i32::from(4 + ((control >> 8) & 3));
    if *timer < 0 {
        let parity = ((*noise >> 15) ^ (*noise >> 12) ^ (*noise >> 11) ^ (*noise >> 10) ^ 1) & 1;
        *noise = (*noise << 1) | parity;
        let period = 0x20000 >> ((control >> 10) & 15);
        *timer += period;
        if *timer < 0 {
            *timer += period;
        }
    }
}
