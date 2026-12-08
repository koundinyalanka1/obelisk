//! CD-XA sound groups, prediction history and conversion to the SPU sample clock.
use super::xa_coefficients::ZIGZAG;
use audio_spu::AdpcmFilter;
use obelisk_media::CdSector;
use std::collections::VecDeque;

const MAX_SECTOR_FRAMES: usize = 18 * 8 * 28 * 2 * 7 / 6;

#[derive(Default)]
struct Interpolator {
    samples: [[i16; 2]; 32],
    next: usize,
    count: u8,
}

impl Interpolator {
    fn push(&mut self, frame: [i16; 2], output: &mut VecDeque<[i16; 2]>) {
        self.samples[self.next] = frame;
        self.next = (self.next + 1) & 31;
        self.count += 1;
        if self.count != 6 {
            return;
        }
        self.count = 0;
        for phase in &ZIGZAG {
            let mut sum = [0i32; 2];
            for (i, &weight) in phase.iter().enumerate() {
                let sample = self.samples[(self.next + 31 - i) & 31];
                for ch in 0..2 {
                    sum[ch] += (i32::from(sample[ch]) * i32::from(weight)) >> 15;
                }
            }
            output.push_back(sum.map(|s| s.clamp(-32768, 32767) as i16));
        }
    }
}

pub(super) struct XaDecoder {
    history: [[i16; 2]; 2],
    interpolator: Interpolator,
    output: VecDeque<[i16; 2]>,
}

impl XaDecoder {
    pub(super) fn new() -> Self {
        Self {
            history: [[0; 2]; 2],
            interpolator: Interpolator::default(),
            output: VecDeque::with_capacity(2 * MAX_SECTOR_FRAMES),
        }
    }

    pub(super) fn clear(&mut self) {
        self.history = [[0; 2]; 2];
        self.interpolator = Interpolator::default();
        self.output.clear();
    }

    pub(super) fn sample(&mut self) -> [i16; 2] {
        self.output.pop_front().unwrap_or_default()
    }

    pub(super) fn decode(&mut self, sector: &CdSector) {
        let coding = sector[19];
        let channels = if coding & 1 != 0 { 2 } else { 1 };
        let repeat = if coding & 4 != 0 { 2 } else { 1 };
        let eight_bit = coding & 16 != 0;
        let units = if eight_bit { 4 } else { 8 };
        let frames = 18 * units * 28 * repeat / channels * 7 / 6;
        // A malformed or excessively dense interleave cannot grow the FIFO.
        if frames > self.output.capacity() - self.output.len() {
            return;
        }
        for group in sector[24..24 + 18 * 128].as_chunks::<128>().0 {
            for first in (0..units).step_by(channels) {
                let mut block = [[0i16; 2]; 28];
                for channel in 0..channels {
                    let unit = first + channel;
                    let filter = AdpcmFilter::new(group[4 + unit] & 0x3f);
                    let history = &mut self.history[channel];
                    for (frame, row) in block.iter_mut().zip(group[16..].as_chunks::<4>().0) {
                        let residual = if eight_bit {
                            i16::from(row[unit]) << 8
                        } else {
                            i16::from(row[unit / 2] >> (4 * (unit & 1))) << 12
                        };
                        let sample = filter.decode(residual, history[0], history[1]);
                        *history = [sample, history[0]];
                        frame[channel] = sample;
                    }
                }
                for mut frame in block {
                    if channels == 1 {
                        frame[1] = frame[0];
                    }
                    for _ in 0..repeat {
                        self.interpolator.push(frame, &mut self.output);
                    }
                }
            }
        }
    }
}

emu_common::state_fields!(Interpolator, samples, next, count ; |s| s.next < 32 && s.count < 6);

impl emu_common::state::State for XaDecoder {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.history.state(stream)?;
        self.interpolator.state(stream)?;
        let mut frames = self.output.len();
        frames.state(stream)?;
        if frames > 2 * MAX_SECTOR_FRAMES {
            return Err(emu_common::state::InvalidState);
        }
        if stream.reading() {
            self.output.resize(frames, [0; 2]);
        }
        for sample in &mut self.output {
            sample.state(stream)?;
        }
        Ok(())
    }
}
