//! PS1 SPU register and transfer unit. Offsets are bytes from 0x1f801c00.
//! Sound generation and ADPCM voice fetches belong to the playback stage.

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
            0x1a6 => self.cursor = usize::from(value) * 4,
            0x1a8 => self.fifo.push(value),
            0x1aa => {
                self.control_pending = true;
                if value & IRQ_ENABLE != IRQ_ENABLE {
                    self.irq = false;
                }
            }
            0x1ae => self.status_override = Some(value),
            0x188 | 0x18a => self.regs[reg + 10] &= !value, // KON clears ENDX
            // Direct volumes are signed 15-bit, current volumes signed 16-bit.
            0x180 | 0x182 if value & 0x8000 == 0 => self.regs[reg + 0x38 / 2] = value << 1,
            0..0x180 if offset % 16 < 4 && value & 0x8000 == 0 => {
                self.regs[(0x200 + (offset / 16) * 4 + offset % 16) / 2] = value << 1;
            }
            _ => {}
        }
        Ok(())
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

    fn sample(&mut self) {
        self.status_override = None;
        if self.control_pending {
            self.apply_control();
        }
        if self.capture_enabled() {
            // Silent CD L/R and voice 1/3 inputs at this milestone.
            for base in [0, 512, 1024, 1536] {
                let word = base + self.capture_pos;
                self.ram[word] = 0;
                self.check_irq(word);
            }
            self.capture_pos = (self.capture_pos + 1) % 512;
        }
    }

    pub fn advance(&mut self, mut ticks: u32) {
        while ticks != 0 {
            let busy = self.transferring();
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
                self.sample();
            }
        }
    }

    pub fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.irq_edge)
    }
}

#[cfg(test)]
mod tests;
