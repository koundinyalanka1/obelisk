//! The 44.1 kHz level generator shared by ADSR and volume sweeps.

#[derive(Clone, Copy, Default)]
pub(super) struct EnvelopeClock(u32);

impl EnvelopeClock {
    pub(super) fn step(
        &mut self,
        rate: u16,
        decreasing: bool,
        exponential: bool,
        inverted: bool,
        frozen: bool,
        level: i32,
    ) -> Option<i32> {
        if frozen {
            return None;
        }
        let shift = rate >> 2;
        let mut step = 7 - i32::from(rate & 3);
        if decreasing ^ inverted {
            step = !step;
        }
        step <<= 11u16.saturating_sub(shift);
        let mut increment = 0x8000u32 >> shift.saturating_sub(11);
        if exponential && decreasing {
            step = (step * level) >> 15;
        } else if exponential && level > 0x6000 {
            if shift <= 10 {
                step >>= if shift == 10 { 1 } else { 2 };
            }
            if shift >= 10 {
                increment >>= if shift == 10 { 1 } else { 2 };
            }
        }
        self.0 += increment.max(1);
        if self.0 < 0x8000 {
            return None;
        }
        self.0 = 0;
        Some(level + step)
    }

    pub(super) fn sweep(&mut self, control: u16, current: i16) -> i16 {
        let rate = control & 0x7f;
        let decreasing = control & 0x2000 != 0;
        let exponential = control & 0x4000 != 0;
        let inverted = control & 0x1000 != 0 && !(exponential && decreasing);
        let Some(next) = self.step(
            rate,
            decreasing,
            exponential,
            inverted,
            rate == 0x7f,
            i32::from(current),
        ) else {
            return current;
        };
        if decreasing {
            if inverted || (exponential && current < 0) {
                next.clamp(-32768, 0) as i16
            } else {
                next.clamp(0, 32767) as i16
            }
        } else {
            next.clamp(-32768, 32767) as i16
        }
    }
}

emu_common::state_fields!(EnvelopeClock, 0 ; |s| s.0 < 0x8000);
