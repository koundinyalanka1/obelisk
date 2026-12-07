use crate::irq::Interrupts;
use crate::raster::{Event, Raster};
use crate::timers::{TimerReg, Timers};

const VBLANK: u16 = 1;

#[derive(Clone, Copy)]
pub(super) enum Register {
    Status,
    Mask,
    Timer(usize, TimerReg),
}

impl Register {
    pub(super) fn decode(addr: u32) -> Option<Self> {
        match addr {
            0x1f80_1070 => Some(Self::Status),
            0x1f80_1074 => Some(Self::Mask),
            0x1f80_1100..=0x1f80_1128 => {
                let reg = match addr & 0xf {
                    0 => TimerReg::Count,
                    4 => TimerReg::Mode,
                    8 => TimerReg::Target,
                    _ => return None,
                };
                Some(Self::Timer(((addr - 0x1f80_1100) >> 4) as usize, reg))
            }
            _ => None,
        }
    }
}

pub(super) struct Timing {
    raster: Raster,
    timers: Timers,
    irq: Interrupts,
    queued: u32,
    deadline: u32,
}

impl Timing {
    pub(super) fn new() -> Self {
        let raster = Raster::new();
        let timers = Timers::new(raster.hblank(), raster.vblank());
        let deadline = raster.ticks_to_edge();
        Self {
            raster,
            timers,
            irq: Interrupts::default(),
            queued: 0,
            deadline,
        }
    }

    fn schedule(&mut self) {
        self.deadline = self.raster.ticks_to_edge();
        if !self.irq.pending() {
            self.deadline = self
                .deadline
                .min(self.timers.irq_horizon(self.irq.mask()))
                .max(1);
        }
    }

    fn commit(&mut self, extra: u32) {
        let queued = core::mem::take(&mut self.queued);
        let mut event = |event| {
            let sources = match event {
                Event::Clocks { system, dots } => self.timers.advance(system, dots),
                Event::HBlank(level) => self.timers.hblank(level),
                Event::VBlank(level) => self.timers.vblank(level) | if level { VBLANK } else { 0 },
            };
            self.irq.latch(sources);
        };
        if queued != 0 {
            self.raster.advance(queued, &mut event);
        }
        if extra != 0 {
            self.raster.advance(extra, event);
        }
        self.schedule();
    }

    fn flush(&mut self) {
        if self.queued != 0 {
            self.commit(0);
        }
    }

    pub(super) fn advance(&mut self, ticks: u32) {
        if ticks < self.deadline - self.queued {
            self.queued += ticks;
        } else {
            self.commit(ticks);
        }
    }

    pub(super) fn irq_level(&self) -> bool {
        self.irq.pending()
    }

    pub(super) fn dma_irq(&mut self) {
        self.flush();
        self.irq.latch(1 << 3);
        self.schedule();
    }

    pub(super) fn ticks_to_field_end(&mut self) -> u32 {
        self.flush();
        self.raster.ticks_to_field_end()
    }

    pub(super) fn visible_odd(&mut self) -> Option<bool> {
        self.flush();
        (!self.raster.vblank()).then(|| self.raster.line() & 1 != 0)
    }

    pub(super) fn read(&mut self, reg: Register) -> u16 {
        self.flush();
        match reg {
            Register::Status => self.irq.status(),
            Register::Mask => self.irq.mask(),
            Register::Timer(index, reg) => self.timers.read(index, reg),
        }
    }

    pub(super) fn write(&mut self, reg: Register, value: u16) {
        self.flush();
        match reg {
            Register::Status => self.irq.ack(value),
            Register::Mask => self.irq.set_mask(value),
            Register::Timer(index, reg) => self.irq.latch(self.timers.write(index, reg, value)),
        }
        self.schedule();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Register::{Mask, Status, Timer};
    use TimerReg::{Count, Mode, Target};

    fn at_line(line: u64) -> u32 {
        (line * 6_825 * 225_792).div_ceil(715_909) as u32
    }

    #[test]
    fn vblank_latches_masked_and_acknowledging_a_held_blank_does_not_retrigger() {
        let mut t = Timing::new();
        t.advance(at_line(256) - 1);
        assert_eq!(t.read(Status), 0);
        t.advance(1);
        assert_eq!(t.read(Status), 1);
        assert!(!t.irq_level());
        t.write(Mask, 1);
        assert!(t.irq_level());
        t.write(Status, !1);
        assert!(!t.irq_level());
        let end = t.ticks_to_field_end();
        t.advance(end);
        assert_eq!(t.read(Status), 0);
        t.advance(at_line(519) - at_line(263) - 1);
        assert!(!t.irq_level());
        t.advance(1);
        assert!(t.irq_level());
    }

    fn configured() -> Timing {
        let mut t = Timing::new();
        for (i, target, mode) in [(0, 97, 0x1d8), (1, 3, 0x158), (2, 593, 0x258)] {
            t.write(Timer(i, Target), target);
            t.write(Timer(i, Mode), mode);
        }
        t.write(Mask, 0x71);
        t
    }

    #[test]
    fn scheduled_irq_level_matches_eager_sampling_at_each_cpu_boundary() {
        let mut lazy = configured();
        let mut eager = configured();
        let mut seen = 0;
        for tick in 1..=21_000 {
            lazy.advance(1);
            eager.advance(1);
            eager.flush();
            assert_eq!(lazy.irq_level(), eager.irq_level(), "tick {tick}");
            if lazy.irq_level() {
                let asserted = lazy.read(Status);
                assert_eq!(asserted, eager.read(Status));
                seen |= asserted;
                lazy.write(Status, !asserted);
                eager.write(Status, !asserted);
            }
        }
        assert_eq!(seen, 0x70);
    }

    #[test]
    fn blank_gates_and_sticky_events_survive_large_stalls_and_irregular_partitioning() {
        let mut a = configured();
        let mut b = configured();
        for t in [&mut a, &mut b] {
            t.write(Timer(0, Mode), 0x015d);
            t.write(Timer(1, Mode), 0x0159);
        }
        for elapsed in [62, 631, 530_017, 517_781, 89_000] {
            a.advance(elapsed);
            let mut left = elapsed;
            for piece in [1, 127, 7, 639, 33].into_iter().cycle() {
                if left == 0 {
                    break;
                }
                let n = piece.min(left);
                b.advance(n);
                left -= n;
            }
            assert_eq!(a.irq_level(), b.irq_level());
            assert_eq!(a.read(Status), b.read(Status));
            assert_eq!(a.ticks_to_field_end(), b.ticks_to_field_end());
            for i in 0..3 {
                for r in [Count, Mode, Target] {
                    assert_eq!(a.read(Timer(i, r)), b.read(Timer(i, r)));
                }
            }
            a.write(Status, 0);
            b.write(Status, 0);
        }
    }
}
