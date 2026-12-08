//! One SPU ADPCM voice. Sample history survives block boundaries and loops.
use super::gaussian::GAUSS;

const SAMPLES: usize = 28;
const FILTER: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Voice {
    phase: Phase,
    envelope_counter: u32,
    address: usize,
    pitch_counter: usize,
    // Three preceding samples plus the current decoded block.
    samples: [i16; SAMPLES + 3],
    flags: u8,
    need_block: bool,
    key_delay: u8,
}

impl Voice {
    pub(super) fn key_on(&mut self, regs: &mut [u16]) {
        *self = Self {
            phase: Phase::Attack,
            address: usize::from(regs[3] & !1) * 4,
            // The four-tap window looks forward into the first decoded block.
            pitch_counter: 3 << 12,
            need_block: true,
            key_delay: 1,
            ..Self::default()
        };
        regs[6] = 0;
        regs[7] = regs[3];
    }

    pub(super) fn key_off(&mut self) {
        if self.phase != Phase::Off {
            self.phase = Phase::Release;
            self.envelope_counter = 0;
        }
    }

    pub(super) fn stop(&mut self, regs: &mut [u16]) {
        self.phase = Phase::Off;
        regs[6] = 0;
    }

    fn envelope(&mut self, regs: &mut [u16]) {
        let a = regs[4];
        let b = regs[5];
        let (shift, step_code, down, exponential) = match self.phase {
            Phase::Off => return,
            Phase::Attack => ((a >> 10) & 31, (a >> 8) & 3, false, a & 0x8000 != 0),
            Phase::Decay => ((a >> 4) & 15, 0, true, true),
            Phase::Sustain => (
                (b >> 8) & 31,
                (b >> 6) & 3,
                b & 0x4000 != 0,
                b & 0x8000 != 0,
            ),
            Phase::Release => (b & 31, 0, true, b & 0x20 != 0),
        };
        let level = i32::from(regs[6] & 0x7fff);
        let mut step = i32::from(7 - step_code);
        if down {
            step = !step;
        }
        step <<= 11u16.saturating_sub(shift);
        let mut increment = 0x8000u32 >> shift.saturating_sub(11);
        if exponential && down {
            step = (step * level) >> 15;
        } else if exponential && level > 0x6000 {
            if shift <= 10 {
                step >>= if shift == 10 { 1 } else { 2 };
            }
            if shift >= 10 {
                increment >>= if shift == 10 { 1 } else { 2 };
            }
        }
        if shift < 31 || (step_code < 3 && self.phase != Phase::Release) {
            increment = increment.max(1);
        }
        self.envelope_counter += increment;
        if self.envelope_counter < 0x8000 {
            return;
        }
        self.envelope_counter = 0;
        let level = (level + step).clamp(0, 0x7fff) as u16;
        regs[6] = level;
        self.phase = match self.phase {
            Phase::Attack if level == 0x7fff => Phase::Decay,
            Phase::Decay if u32::from(level) <= (u32::from(a & 15) + 1) * 0x800 => Phase::Sustain,
            Phase::Release if level == 0 => Phase::Off,
            phase => phase,
        };
    }

    fn decode(&mut self, ram: &[u16], regs: &mut [u16]) {
        let header = ram[self.address];
        let shift = match header & 15 {
            0..=12 => header & 15,
            _ => 9,
        };
        let (a, b) = FILTER
            .get(usize::from((header >> 4) & 7))
            .copied()
            .unwrap_or_default();
        self.flags = (header >> 8) as u8;
        if self.flags & 4 != 0 {
            regs[7] = (self.address / 4) as u16;
        }
        self.samples.copy_within(SAMPLES.., 0);
        for i in 0..SAMPLES {
            let packed = ram[self.address + 1 + i / 4];
            let nibble = ((packed >> (4 * (i % 4))) << 12) as i16;
            let predicted = i32::from(self.samples[i + 2]) * a + i32::from(self.samples[i + 1]) * b;
            let value = i32::from(nibble >> shift) + ((predicted + 32) >> 6);
            self.samples[i + 3] = value.clamp(-32768, 32767) as i16;
        }
        self.need_block = false;
    }

    // Output before voice volume, completion flag, and the address of a fetched block.
    pub(super) fn render(
        &mut self,
        ram: &[u16],
        regs: &mut [u16],
        modulation: Option<i16>,
        noise: Option<i16>,
    ) -> (i16, bool, Option<usize>) {
        if self.phase == Phase::Off {
            return (0, false, None);
        }
        let fetched = self.need_block.then_some(self.address);
        if self.need_block {
            self.decode(ram, regs);
        }
        let sample = noise.map_or_else(
            || {
                let i = (self.pitch_counter >> 4) & 255;
                let j = self.pitch_counter >> 12;
                let weights = [GAUSS[255 - i], GAUSS[511 - i], GAUSS[256 + i], GAUSS[i]];
                weights
                    .into_iter()
                    .zip(&self.samples[j..])
                    .map(|(w, s)| i32::from(w) * i32::from(*s))
                    .sum::<i32>()
                    >> 15
            },
            i32::from,
        );
        let out = ((sample * i32::from(regs[6] as i16)) >> 15) as i16;
        if self.key_delay > 0 {
            self.key_delay -= 1;
        } else {
            self.envelope(regs);
        }
        let pitch = modulation.map_or(regs[2], |previous| {
            ((i32::from(regs[2] as i16) * (i32::from(previous) + 32768)) >> 15) as u16
        });
        self.pitch_counter += usize::from(pitch.min(0x4000));
        let mut ended = false;
        if self.pitch_counter >= SAMPLES * 0x1000 {
            self.pitch_counter -= SAMPLES * 0x1000;
            self.need_block = true;
            ended = self.flags & 1 != 0;
            self.address = if ended {
                if self.flags & 2 == 0 {
                    self.stop(regs);
                }
                usize::from(regs[7] & !1) * 4
            } else {
                (self.address + 8) % ram.len()
            };
        }
        (out, ended, fetched)
    }
}
