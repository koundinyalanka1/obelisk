use crate::devices::irq::Interrupts;
use crate::devices::raster::{Beam, Event, Raster, Video};
use crate::devices::timers::{TimerReg, Timers};

const VBLANK: u16 = 1;

#[derive(Clone, Copy)]
pub(crate) enum Register {
    Status,
    Mask,
    Timer(usize, TimerReg),
}

impl Register {
    pub(crate) fn decode(addr: u32) -> Option<Self> {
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

/// The mode, length in subticks and visible lines of a field, and whether it
/// is the long field of an interlaced pair (always true without interlace).
pub(crate) struct Field {
    pub(crate) video: Video,
    pub(crate) subticks: u64,
    pub(crate) height: usize,
    pub(crate) long: bool,
}

pub(crate) struct Timing {
    raster: Raster,
    timers: Timers,
    irq: Interrupts,
    queued: u32,
    deadline: u32,
}

impl Timing {
    pub(crate) fn new(video: Video) -> Self {
        let raster = Raster::new(video);
        let timers = Timers::new(raster.hblank(), raster.vblank());
        let deadline = raster.ticks_to_vblank_or_field_end();
        Self {
            raster,
            timers,
            irq: Interrupts::default(),
            queued: 0,
            deadline,
        }
    }

    fn schedule(&mut self) {
        self.deadline = self.raster.ticks_to_vblank_or_field_end();
        if !self.irq.pending() {
            self.deadline = self
                .deadline
                .min(self.timers.horizon(self.irq.mask(), Some(&self.raster)))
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

    pub(crate) fn advance(&mut self, ticks: u32) {
        if ticks < self.deadline - self.queued {
            self.queued += ticks;
        } else {
            self.commit(ticks);
        }
    }

    pub(crate) fn irq_level(&self) -> bool {
        self.irq.pending()
    }

    pub(crate) fn ticks_to_event(&self) -> u32 {
        self.deadline - self.queued
    }

    pub(crate) fn dma_irq(&mut self) {
        self.device_irq(1 << 3);
    }

    pub(crate) fn spu_irq(&mut self) {
        self.device_irq(1 << 9);
    }

    pub(crate) fn sio_irq(&mut self) {
        self.device_irq(1 << 7);
    }

    pub(crate) fn cdrom_irq(&mut self) {
        self.device_irq(1 << 2);
    }

    pub(crate) fn gpu_irq(&mut self) {
        self.device_irq(1 << 1);
    }

    fn device_irq(&mut self, bits: u16) {
        self.flush();
        self.irq.latch(bits);
        self.schedule();
    }

    /// Number of ticks strictly before a change in drawing parity, if
    /// this advance reaches it. Queued clocks are already charged to the GPU.
    pub(crate) fn drawing_field_edge(&self, ticks: u32) -> Option<(u32, bool)> {
        if ticks < self.ticks_to_event() {
            return None;
        }
        let (at, odd) = self.raster.drawing_field_edge()?;
        let until = at - self.queued;
        (until <= ticks).then_some((until - 1, odd))
    }

    pub(crate) fn ticks_to_field_end(&mut self) -> u32 {
        self.flush();
        self.raster.ticks_to_field_end()
    }

    #[cfg(test)]
    pub(crate) fn ticks_to_edge(&mut self) -> u32 {
        self.flush();
        self.raster.ticks_to_edge()
    }

    pub(crate) fn beam(&mut self) -> Beam {
        self.flush();
        // HBlank straddles the row wrap. VBlank already ends at a
        // vertical deadline and has no visible row parity.
        #[cfg(feature = "geometry-timing")]
        {
            if !self.raster.final_hblank() {
                self.deadline = self.deadline.min(self.beam_horizon());
            }
        }
        self.raster.beam()
    }

    // The last HBlank can straddle the field boundary even when both
    // sides are in VBlank. Field parity still changes there.
    #[cfg(feature = "geometry-timing")]
    fn beam_horizon(&self) -> u32 {
        if self.raster.vblank() {
            self.raster.ticks_to_field_end()
        } else {
            self.raster.ticks_to_line_end()
        }
    }

    /// Include queued clocks when checking the proof interval.
    #[cfg(feature = "geometry-timing")]
    pub(crate) fn stable_beam(&self) -> Option<Beam> {
        (!self.raster.final_hblank() && self.deadline <= self.beam_horizon())
            .then(|| self.raster.beam())
    }

    /// Hands GP1(06h)-(08h) to the raster for the next field. The time
    /// already elapsed must cross any field start under the old settings.
    pub(crate) fn set_video(&mut self, video: Video) {
        if self.raster.pending() != video {
            self.flush();
            self.raster.set_video(video);
            self.schedule();
        }
    }

    /// The field in progress. Call at a field start.
    pub(crate) fn field(&mut self) -> Field {
        self.flush();
        Field {
            video: self.raster.video(),
            subticks: self.raster.field_subticks(),
            height: self.raster.height(),
            long: self.raster.beam().field,
        }
    }

    pub(crate) fn stable_read(&self, reg: Register) -> Option<u16> {
        // The last blank's queued ticks and observation deadline are
        // serialized. Keep the scalar flush at every original observation.
        if self.raster.final_hblank() {
            return None;
        }
        match reg {
            Register::Mask => Some(self.irq.mask()),
            Register::Timer(i, TimerReg::Target) => Some(self.timers.target(i)),
            Register::Status => {
                // Masked edges still change I_STAT. Already latched bits
                // cannot change again until an acknowledging write.
                let bits = self.irq.status();
                (self.timers.horizon(!bits, Some(&self.raster)) >= self.deadline).then_some(bits)
            }
            _ => None,
        }
    }

    pub(crate) fn count_at(&self, index: usize, elapsed: u32) -> Option<u16> {
        if self.raster.final_hblank()
            || elapsed >= self.ticks_to_event()
            || self.queued + elapsed >= self.raster.ticks_to_field_end()
        {
            return None;
        }
        self.timers
            .project_count(index, self.queued + elapsed, &self.raster)
    }

    pub(crate) fn read(&mut self, reg: Register) -> u16 {
        self.flush();
        match reg {
            Register::Status => self.irq.status(),
            Register::Mask => self.irq.mask(),
            Register::Timer(index, reg) => self.timers.read(index, reg),
        }
    }

    pub(crate) fn write(&mut self, reg: Register, value: u16) {
        self.flush();
        match reg {
            Register::Status => self.irq.ack(value),
            Register::Mask => self.irq.set_mask(value),
            Register::Timer(index, reg) => self.irq.latch(self.timers.write(index, reg, value)),
        }
        self.schedule();
    }
}

emu_common::state_fields!(
    Timing,
    raster, timers, irq, queued, deadline;
    |s| s.deadline > 0 && s.queued < s.deadline
);

#[cfg(test)]
mod tests {
    use super::*;
    use Register::{Mask, Status, Timer};
    use TimerReg::{Count, Mode, Target};

    fn at_line(line: u64) -> u32 {
        (line * 6_825 * 225_792).div_ceil(715_909) as u32
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn stable_beam_expires_before_any_change_of_row_or_field() {
        let mut t = Timing::new(Video::RESET);
        let mut eager = Timing::new(Video::RESET);
        let mut active = 0;
        let mut blank = 0;
        for mode in [0x20, 0x24, 0x2c, 0x08, 0] {
            let video = Video {
                mode,
                ..Video::RESET
            };
            t.set_video(video);
            eager.set_video(video);
            for _ in 0..1800 {
                let duration = t.ticks_to_event();
                let start = t.stable_beam();
                if let Some(beam) = start {
                    if beam.row.is_some() {
                        active += 1;
                    } else {
                        blank += 1;
                    }
                }
                // A later burst can start with ticks still queued. Compare
                // both sides of a split against an eagerly flushed raster.
                for step in [duration / 2, (duration - 1) / 2] {
                    t.advance(step);
                    eager.advance(step);
                    assert_eq!(t.stable_beam(), start);
                    let current = eager.beam();
                    if let Some(beam) = start {
                        assert_eq!(beam, current);
                    }
                }
                t.advance(1);
                eager.advance(1);
                assert_eq!(t.beam(), eager.beam());
            }
        }
        assert!(blank > 10 && active > 1000);
    }

    #[test]
    fn last_hblank_reads_preserve_the_saved_clock_remainder() {
        let mut t = Timing::new(Video::RESET);
        let before_end = t.ticks_to_field_end() - 6;
        t.advance(before_end);
        assert!(t.raster.final_hblank());
        t.advance(2);
        assert_eq!(t.queued, 2);
        assert_eq!(t.stable_read(Mask), None);
        assert_eq!(t.stable_read(Status), None);
        assert_eq!(t.stable_read(Timer(2, Target)), None);
        assert_eq!(t.count_at(2, 1), None);
        #[cfg(feature = "geometry-timing")]
        assert_eq!(t.stable_beam(), None);
        t.read(Timer(2, Count));
        assert_eq!(t.raster.ticks_to_field_end(), 4);
        t.advance(4);
        assert_eq!(t.queued, 4);
        assert_eq!(t.ticks_to_field_end(), at_line(526) - at_line(263));
    }

    #[test]
    fn stable_interrupt_status_accounts_for_masked_edges() {
        let mut t = Timing::new(Video::RESET);
        t.write(Timer(0, Target), 8);
        t.write(Timer(0, Mode), 0x50);
        assert_eq!(t.stable_read(Mask), Some(0));
        assert_eq!(t.stable_read(Status), None);
        t.advance(8);
        assert_eq!(t.read(Status), 0x10);
        assert_eq!(t.stable_read(Status), Some(0x10));
        t.write(Status, !0x10);
        assert_eq!(t.stable_read(Status), Some(0));
        assert_eq!(t.stable_read(Timer(0, Mode)), None);
        assert_ne!(t.read(Timer(0, Mode)) & (1 << 11), 0);
        assert_eq!(t.read(Timer(0, Mode)) & (1 << 11), 0);
    }

    #[test]
    fn projected_counts_match_committed_reads_including_divider_and_reset_phase() {
        for (index, modes) in [
            (0, &[0, 8, 3, 5, 7][..]),
            (1, &[0, 0x100, 0x108, 3]),
            (2, &[0, 1, 0x200, 0x208, 0x20b]),
        ] {
            for &mode in modes {
                for phase in 0..8 {
                    for delta in [0, 1, 2, 7, 8, 16, 23, 57, 2047, 5000] {
                        let mut t = Timing::new(Video::RESET);
                        t.advance(phase);
                        t.write(Timer(index, Target), 3);
                        t.write(Timer(index, Mode), mode);
                        t.advance(2);
                        assert_eq!(t.stable_read(Timer(index, Target)), Some(3));
                        assert_eq!(t.stable_read(Timer(index, Count)), None);
                        let projected = t.count_at(index, delta);
                        if index == 2 || (mode == 0 || delta < 57) {
                            assert!(projected.is_some());
                        }
                        t.advance(delta);
                        if let Some(value) = projected {
                            assert_eq!(
                                value,
                                t.read(Timer(index, Count)),
                                "{index} {mode} {phase} {delta}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn vblank_latches_masked_and_acknowledging_a_held_blank_does_not_retrigger() {
        let mut t = Timing::new(Video::RESET);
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

    #[test]
    fn vertical_deadlines_preserve_timer_modes_at_each_tick() {
        assert!(Timing::new(Video::RESET).ticks_to_event() > 30_000);
        for index in 0..3 {
            for sync in 0..8 {
                for clock in 0..4 {
                    let make = || {
                        let mut t = Timing::new(Video::RESET);
                        t.advance(at_line(14));
                        t.write(Timer(index, Target), if index == 1 { 3 } else { 137 });
                        t.write(Timer(index, Mode), 0xd8 | sync | (clock << 8));
                        t.write(Mask, 16 << index);
                        t
                    };
                    let (mut lazy, mut eager) = (make(), make());
                    for tick in 1..=12_000 {
                        lazy.advance(1);
                        eager.advance(1);
                        eager.flush();
                        assert_eq!(
                            lazy.irq_level(),
                            eager.irq_level(),
                            "{index} {sync} {clock} {tick}"
                        );
                        if eager.irq_level() {
                            assert_eq!(lazy.read(Status), eager.read(Status));
                            lazy.write(Status, 0);
                            eager.write(Status, 0);
                        }
                    }
                    for reg in [Count, Mode, Target] {
                        assert_eq!(lazy.read(Timer(index, reg)), eager.read(Timer(index, reg)));
                    }
                }
            }
        }
    }

    fn configured() -> Timing {
        let mut t = Timing::new(Video::RESET);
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
