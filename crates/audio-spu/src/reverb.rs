//! SPU reverb runs one side of the delay network per 44.1 kHz sample.
//! Register ordering, reflection stages and FIR taps follow psx-spx, SPU Reverb.
use super::RAM_WORDS;

// Nonzero even taps of the symmetric 39-tap half-band filter. Odd tap 19 is 0x4000.
const HALF: [i32; 10] = [-1, 2, -10, 35, -103, 266, -616, 1332, -2960, 10246];

// The worst-case absolute sum, including the center tap, fits i32.
// Widen before adding, and round only after accumulating the whole FIR.
#[inline]
fn even_fir<const N: usize, const STEP: usize>(samples: &[i16; N], end: usize) -> i32 {
    const { assert!(N.is_power_of_two() && N > 19 * STEP) };
    let sample = |i| i32::from(samples[(end + N - i * STEP) & (N - 1)]);
    HALF.into_iter()
        .enumerate()
        .map(|(i, tap)| (sample(i) + sample(19 - i)) * tap)
        .sum()
}

fn clip(value: i32) -> i16 {
    value.clamp(-32768, 32767) as i16
}

fn scale(value: i32, factor: u16) -> i32 {
    ((i64::from(value) * i64::from(factor as i16)) >> 15) as i32
}

struct WorkArea<'a> {
    ram: &'a mut [u16],
    cursor: usize,
    base: usize,
    writable: bool,
    irq_word: Option<usize>,
    irq: bool,
}

impl WorkArea<'_> {
    fn address(&self, offset: i32) -> usize {
        let addr = self.cursor as i32 + offset;
        if (self.base as i32..RAM_WORDS as i32).contains(&addr) {
            addr as usize
        } else {
            let span = (RAM_WORDS - self.base) as i32;
            let wrapped = if addr >= RAM_WORDS as i32 {
                addr - span
            } else {
                addr + span
            };
            if (self.base as i32..RAM_WORDS as i32).contains(&wrapped) {
                wrapped as usize
            } else {
                self.base + (addr - self.base as i32).rem_euclid(span) as usize
            }
        }
    }

    fn read(&self, offset: i32) -> i32 {
        i32::from(self.ram[self.address(offset)] as i16)
    }

    fn store(&mut self, offset: i32, value: i16) {
        let word = self.address(offset);
        // SCPH-5501 reverb IRQ tests observe destination accesses even with
        // writes disabled. Merely reading a comb tap does not raise IRQ9.
        self.irq |= self.irq_word == Some(word);
        if self.writable {
            self.ram[word] = value as u16;
        }
    }

    fn channel(&mut self, side: usize, input: i16, reg: &[u16]) -> i16 {
        let offset = |r: usize| i32::from(reg[r]) * 4;
        let input = scale(i32::from(input), reg[30 + side]);
        let reflection = |area: &Self, src: usize, dst: usize| {
            let prev = area.read(offset(dst) - 1);
            let wall = scale(area.read(offset(src)), reg[7]);
            let source = i32::from(clip(input + wall));
            let alpha = reg[2];
            // Inverting a Q15 coefficient of -1 overflows on the SPU.
            let previous = if alpha == 0x8000 {
                -prev
            } else {
                prev - scale(prev, alpha)
            };
            clip(scale(source, alpha) + previous)
        };
        let same = reflection(self, 16 + side, 10 + side);
        let cross = reflection(self, 24 + (side ^ 1), 18 + side);
        self.store(offset(10 + side), same);
        self.store(offset(18 + side), cross);

        let mut wet = 0;
        for (index, tap) in [12, 14, 20, 22].into_iter().enumerate() {
            wet += scale(self.read(offset(tap + side)), reg[3 + index]);
        }
        for stage in 0..2 {
            let dest = offset(26 + stage * 2 + side);
            let feedback = self.read(dest - offset(stage));
            let gain = reg[8 + stage];
            let delayed = clip(wet - scale(feedback, gain));
            self.store(dest, delayed);
            wet = feedback + scale(i32::from(delayed), gain);
        }
        clip(wet)
    }
}

pub(super) struct Reverb {
    base: usize,
    cursor: usize,
    input: [[i16; 64]; 2],
    output: [[i16; 32]; 2],
    clock: usize,
}

impl Default for Reverb {
    fn default() -> Self {
        Self {
            base: 0,
            cursor: 0,
            input: [[0; 64]; 2],
            output: [[0; 32]; 2],
            clock: 0,
        }
    }
}

impl Reverb {
    pub(super) fn set_base(&mut self, value: u16) {
        self.base = usize::from(value) * 4;
        self.cursor = self.base;
    }

    pub(super) fn sample(
        &mut self,
        ram: &mut [u16],
        reg: &[u16],
        send: [i32; 2],
        writable: bool,
        irq_word: Option<usize>,
    ) -> ([i16; 2], bool) {
        let time = self.clock;
        let side = time & 1;
        for (ch, value) in send.into_iter().enumerate() {
            self.input[ch][time] = clip(value);
        }
        let pair = time & !1;
        let mut acc = i32::from(self.input[side][(pair + 64 - 19) & 63]) * 0x4000;
        acc += even_fir::<64, 2>(&self.input[side], pair);
        let mut work = WorkArea {
            ram,
            cursor: self.cursor,
            base: self.base,
            writable,
            irq_word,
            irq: false,
        };
        self.output[side][time / 2] = work.channel(side, clip(acc >> 15), reg);
        let irq = work.irq;
        if side == 1 {
            self.cursor += 1;
            if self.cursor == RAM_WORDS {
                self.cursor = self.base;
            }
        }
        // Use only completed stereo pairs. The odd FIR phase is a pure delay.
        let out = self.output.each_ref().map(|samples| {
            if side == 0 {
                samples[(time / 2 + 32 - 10) & 31]
            } else {
                let sum = even_fir::<32, 1>(samples, time / 2);
                clip(sum >> 14)
            }
        });
        self.clock = (time + 1) & 63;
        (out, irq)
    }
}

emu_common::state_fields!(
    Reverb,
    base, cursor, input, output, clock;
    |s| s.base <= s.cursor && s.cursor < RAM_WORDS && s.clock < 64
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_taps_match_every_original_phase_with_signed_extremes() {
        const FULL: [i32; 20] = [
            -1, 2, -10, 35, -103, 266, -616, 1332, -2960, 10246, 10246, -2960, 1332, -616, 266,
            -103, 35, -10, 2, -1,
        ];
        let samples: [i16; 64] = core::array::from_fn(|i| match i % 5 {
            0 => i16::MIN,
            1 => i16::MAX,
            _ => (i * 17011) as i16,
        });
        for end in 0..64 {
            let reference = |step: usize, len: usize| {
                FULL.iter()
                    .enumerate()
                    .map(|(i, &tap)| i32::from(samples[(end + len - i * step) % len]) * tap)
                    .sum::<i32>()
            };
            assert_eq!(even_fir::<64, 2>(&samples, end), reference(2, 64));
            assert_eq!(
                even_fir::<32, 1>(samples.first_chunk().unwrap(), end & 31),
                reference(1, 32)
            );
        }
    }

    #[test]
    fn reverb_offsets_match_euclidean_wrap_including_tiny_work_areas() {
        for base in [0, 4, RAM_WORDS / 2, RAM_WORDS - 20, RAM_WORDS - 4] {
            for cursor in [base, RAM_WORDS - 1] {
                let area = WorkArea {
                    ram: &mut [],
                    cursor,
                    base,
                    writable: false,
                    irq_word: None,
                    irq: false,
                };
                let span = (RAM_WORDS - base) as i32;
                for offset in [-262140, -span, -1, 0, 1, span, 262140] {
                    let expected =
                        base + ((cursor - base) as i32 + offset).rem_euclid(span) as usize;
                    assert_eq!(area.address(offset), expected);
                }
            }
        }
    }
}
