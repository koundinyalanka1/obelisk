//! PS1-compatible motion decoder. CPU and DMA feed the same finite FIFOs.
use cpu_r3000a::BusFault;

#[cfg(test)]
mod tests;
pub(crate) mod transform;

#[derive(Clone, Copy)]
enum Command {
    Idle,
    Quant(usize),
    Scale(usize),
    Decode,
}

pub(crate) struct Mdec {
    quant: [[u8; 64]; 2],
    scale: [i16; 64],
    command: Command,
    remaining: u16,
    count_status: u16,
    flags: u32,
    enables: u32,
    input: [u16; 64],
    head: usize,
    buffered: usize,
    block: usize, // Y1..Y4, Cr, Cb, in hardware status encoding
    coeff: [i32; 64],
    nonzero_rows: u8,
    position: Option<usize>,
    qscale: i32,
    chroma: [[i32; 64]; 2],
    output: [u32; 48],
    output_block: usize,
    words: usize,
    cursor: usize,
}

impl Mdec {
    pub(crate) fn new() -> Self {
        Self {
            quant: [[0; 64]; 2],
            scale: [0; 64],
            command: Command::Idle,
            remaining: 0,
            count_status: 0,
            flags: 0,
            enables: 0,
            input: [0; 64],
            head: 0,
            buffered: 0,
            block: 4,
            coeff: [0; 64],
            nonzero_rows: 0,
            position: None,
            qscale: 0,
            chroma: [[0; 64]; 2],
            output: [0; 48],
            output_block: 4,
            words: 0,
            cursor: 0,
        }
    }

    pub(crate) fn control(&mut self, word: u32) {
        if word >> 31 != 0 {
            // MDEC1 reset aborts the stream and preserves the programmed tables.
            self.command = Command::Idle;
            self.remaining = 0;
            self.count_status = 0;
            self.flags = 0;
            self.buffered = 0;
            self.block = 4;
            self.position = None;
            self.words = 0;
            self.cursor = 0;
        }
        self.enables = word & 0x6000_0000;
    }

    fn output_ready(&self) -> bool {
        self.cursor < self.words
    }

    pub(crate) fn dma_in(&self) -> bool {
        self.enables & (1 << 30) != 0 && self.remaining != 0 && self.buffered <= 62
    }

    pub(crate) fn dma_out(&self) -> bool {
        self.enables & (1 << 29) != 0 && self.output_ready()
    }

    pub(crate) fn status(&self) -> u32 {
        let block = if self.output_ready() {
            self.output_block
        } else {
            self.block
        };
        (u32::from(!self.output_ready()) << 31)
            | (u32::from(self.buffered > 62) << 30)
            | (u32::from(self.remaining != 0 || self.buffered != 0) << 29)
            | (u32::from(self.dma_in()) << 28)
            | (u32::from(self.dma_out()) << 27)
            | self.flags
            | ((block as u32) << 16)
            | u32::from(self.count_status)
    }

    pub(crate) fn write(&mut self, word: u32) -> Result<(), BusFault> {
        if self.remaining == 0 {
            if self.buffered != 0 {
                return Err(BusFault::Unsupported);
            }
            self.flags = (word >> 2) & 0x0780_0000;
            self.block = 4;
            self.position = None;
            (self.command, self.remaining) = match word >> 29 {
                1 => (Command::Decode, word as u16),
                2 => (Command::Quant(0), if word & 1 != 0 { 32 } else { 16 }),
                3 => (Command::Scale(0), 32),
                _ => (Command::Idle, 0),
            };
            self.count_status = match self.command {
                Command::Idle => word as u16,
                _ => self.remaining.wrapping_sub(1),
            };
            return Ok(());
        }
        match self.command {
            Command::Quant(offset) => {
                self.quant[offset / 64][offset % 64..offset % 64 + 4]
                    .copy_from_slice(&word.to_le_bytes());
                self.command = Command::Quant(offset + 4);
            }
            Command::Scale(offset) => {
                self.scale[offset] = (word as i16) >> 3;
                self.scale[offset + 1] = ((word >> 16) as i16) >> 3;
                self.command = Command::Scale(offset + 2);
            }
            Command::Decode => {
                if self.buffered > 62 {
                    // A CPU store with the input FIFO full leaves the parameter
                    // count unchanged. DMA0 waits for its request instead.
                    return Ok(());
                }
                let tail = (self.head + self.buffered) & 63;
                self.input[tail] = word as u16;
                self.input[(tail + 1) & 63] = (word >> 16) as u16;
                self.buffered += 2;
            }
            Command::Idle => unreachable!(),
        }
        self.remaining -= 1;
        self.count_status = self.remaining.wrapping_sub(1);
        self.pump();
        Ok(())
    }

    fn pump(&mut self) {
        while self.buffered != 0 && !self.output_ready() {
            let code = self.input[self.head];
            self.head = (self.head + 1) & 63;
            self.buffered -= 1;
            self.coefficient(code);
        }
    }

    fn coefficient(&mut self, code: u16) {
        let run = usize::from(code >> 10);
        let sample = i32::from(((code << 6) as i16) >> 6);
        let depth = (self.flags >> 25) & 3;
        let table = &self.quant[usize::from(depth >= 2 && self.block >= 4)];
        let (k, value) = if let Some(last) = self.position {
            let k = last + run + 1;
            if k >= 64 {
                let decoded = transform::idct(&self.coeff, &self.scale, self.nonzero_rows);
                if depth >= 2 && self.block >= 4 {
                    self.chroma[self.block - 4] = decoded;
                } else {
                    self.output_block = self.block;
                    self.cursor = 0;
                    self.words = transform::pack(
                        self.flags,
                        self.block,
                        &decoded,
                        &self.chroma,
                        &mut self.output,
                    );
                }
                if depth >= 2 {
                    self.block = (self.block + 1) % 6;
                }
                self.position = None;
                return;
            }
            (k, (sample * i32::from(table[k]) * self.qscale + 4) >> 3)
        } else {
            if code == 0xfe00 {
                return;
            }
            self.coeff.fill(0);
            self.nonzero_rows = 0;
            self.qscale = run as i32;
            (0, sample * i32::from(table[0]))
        };
        let (index, value) = if self.qscale == 0 {
            (k, sample * 2)
        } else {
            (transform::ZIGZAG[k], value)
        };
        self.coeff[index] = value.clamp(-1024, 1023);
        if value != 0 {
            self.nonzero_rows |= 1 << (index / 8);
        }
        self.position = Some(k);
    }

    /// Difference from the sequential DMA1 destination, in bytes. CPU reads
    /// return tile order. The DMA address generator interleaves the two halves of each row.
    pub(crate) fn dma_offset(&self) -> i32 {
        if self.output_block >= 4 {
            return 0;
        }
        let row_words = self.words / 8;
        let row = self.cursor / row_words;
        let right = self.output_block & 1;
        ((row as i32 - 7 * right as i32) * row_words as i32) * 4
    }

    /// Consume only buffered output. The last read runs the decoder and
    /// can change both request lines, so it belongs to the scalar path.
    /// A rejected destination must leave the next word unconsumed.
    pub(super) fn drain_dma(&mut self, limit: u32, mut write: impl FnMut(i32, u32) -> bool) -> u32 {
        let count = limit.min(self.words.saturating_sub(self.cursor + 1) as u32);
        if count < 2 {
            return 0;
        }
        let mut moved = 0;
        while moved < count && write(self.dma_offset(), self.output[self.cursor]) {
            self.cursor += 1;
            moved += 1;
        }
        moved
    }

    pub(crate) fn read(&mut self) -> Result<u32, BusFault> {
        if !self.output_ready() {
            return Err(BusFault::Unsupported);
        }
        let result = self.output[self.cursor];
        self.cursor += 1;
        if !self.output_ready() {
            self.pump();
        }
        Ok(result)
    }
}

emu_common::state_enum!(Command, 0 => Idle, 1 => Quant(offset), 2 => Scale(offset), 3 => Decode);

impl emu_common::state::State for Mdec {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.quant.state(stream)?;
        self.scale.state(stream)?;
        self.command.state(stream)?;
        self.remaining.state(stream)?;
        self.count_status.state(stream)?;
        self.flags.state(stream)?;
        self.enables.state(stream)?;
        self.input.state(stream)?;
        self.head.state(stream)?;
        self.buffered.state(stream)?;
        self.block.state(stream)?;
        self.coeff.state(stream)?;
        self.position.state(stream)?;
        self.qscale.state(stream)?;
        self.chroma.state(stream)?;
        self.output.state(stream)?;
        self.output_block.state(stream)?;
        self.words.state(stream)?;
        self.cursor.state(stream)?;
        if stream.reading() {
            if !self.valid_state() {
                return Err(emu_common::state::InvalidState);
            }
            self.nonzero_rows = self
                .coeff
                .as_chunks::<8>()
                .0
                .iter()
                .enumerate()
                .fold(0, |mask, (n, row)| mask | (u8::from(*row != [0; 8]) << n));
        }
        Ok(())
    }
}

impl Mdec {
    fn valid_state(&self) -> bool {
        self.scale.iter().all(|v| (-4096..=4095).contains(v))
            && self.coeff.iter().all(|v| (-1024..=1023).contains(v))
            && self
                .chroma
                .as_flattened()
                .iter()
                .all(|v| (-16384..=16384).contains(v))
            && self.head < 64
            && self.buffered <= 64
            && self.block < 6
            && self.output_block < 6
            && self.position.unwrap_or(0) < 64
            && self.words <= 48
            && self.cursor <= self.words
            && (0..64).contains(&self.qscale)
            && match self.command {
                Command::Idle => self.remaining == 0,
                Command::Quant(o) => {
                    o.is_multiple_of(4) && o <= 128 && usize::from(self.remaining) <= (128 - o) / 4
                }
                Command::Scale(o) => {
                    o.is_multiple_of(2) && o <= 64 && usize::from(self.remaining) <= (64 - o) / 2
                }
                Command::Decode => true,
            }
    }
}
