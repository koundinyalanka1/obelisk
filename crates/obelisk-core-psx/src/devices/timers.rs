#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimerReg {
    Count,
    Mode,
    Target,
}

const SYNC: u16 = 1;
const RESET_AT_TARGET: u16 = 1 << 3;
const IRQ_TARGET: u16 = 1 << 4;
const IRQ_MAX: u16 = 1 << 5;
const REPEAT: u16 = 1 << 6;
const TOGGLE: u16 = 1 << 7;
const EXTERNAL: u16 = 1 << 8;
const DIV8: u16 = 1 << 9;
const IRQ_INACTIVE: u16 = 1 << 10;
const HIT_TARGET: u16 = 1 << 11;
const HIT_MAX: u16 = 1 << 12;
const WRITABLE: u16 = IRQ_INACTIVE - 1;
const RANGE: u32 = 1 << 16;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Clock {
    System,
    Dots,
    HBlank,
    Div8,
}

impl Clock {
    fn select(index: usize, mode: u16) -> Self {
        match index {
            0 if mode & EXTERNAL != 0 => Self::Dots,
            1 if mode & EXTERNAL != 0 => Self::HBlank,
            2 if mode & DIV8 != 0 => Self::Div8,
            _ => Self::System,
        }
    }

    fn reset_period(self, target: u16) -> u32 {
        if target == 0 {
            return 0;
        }
        let reset_ticks = match self {
            Self::System => 2,
            Self::Dots => 1,
            Self::HBlank | Self::Div8 => 0,
        };
        u32::from(target) + reset_ticks
    }
}

#[derive(Clone, Copy)]
struct Series {
    first: u32,
    period: u32,
}

impl Series {
    const NEVER: Self = Self::once(u32::MAX);

    const fn once(first: u32) -> Self {
        Self { first, period: 0 }
    }

    fn wrapping(from: u16, to: u16) -> Self {
        let distance = u32::from(to.wrapping_sub(from));
        Self {
            first: if distance == 0 { RANGE } else { distance },
            period: RANGE,
        }
    }

    fn hits(self, ticks: u32) -> Hits {
        if self.first == u32::MAX || ticks < self.first {
            return Hits::default();
        }
        let elapsed = ticks - self.first;
        let extra = elapsed.checked_div(self.period).unwrap_or(0);
        Hits {
            count: 1 + extra,
            at_end: extra * self.period == elapsed,
        }
    }

    fn after_first(self, earliest: u32) -> u32 {
        if self.first != earliest {
            self.first
        } else if self.period == 0 {
            u32::MAX
        } else {
            self.first + self.period
        }
    }
}

#[derive(Default)]
struct Hits {
    count: u32,
    at_end: bool,
}

impl Hits {
    fn now(hit: bool) -> Self {
        Self {
            count: u32::from(hit),
            at_end: hit,
        }
    }
}

#[derive(Clone, Copy)]
struct Counter {
    count: u16,
    target: u16,
    mode: u16,
    hold_zero: bool,
    initial_zero: bool,
    shot_fired: bool,
    sync_released: bool,
}

impl Counter {
    const RESET: Self = Self {
        count: 0,
        target: 0,
        mode: IRQ_INACTIVE,
        hold_zero: false,
        initial_zero: true,
        shot_fired: false,
        sync_released: false,
    };

    fn running(&self, index: usize, blank: bool) -> bool {
        if self.mode & SYNC == 0 {
            return true;
        }
        let sync_mode = (self.mode >> 1) & 3;
        if index == 2 {
            return matches!(sync_mode, 1 | 2);
        }
        match sync_mode {
            0 => !blank,
            1 => true,
            2 => blank,
            _ => self.sync_released,
        }
    }

    fn blank_entry(&mut self) -> bool {
        match self.mode & 7 {
            3 | 5 => self.set_count(0, true),
            7 => {
                self.sync_released = true;
                false
            }
            _ => false,
        }
    }

    fn read(&mut self, reg: TimerReg) -> u16 {
        match reg {
            TimerReg::Count => self.count,
            TimerReg::Target => self.target,
            TimerReg::Mode => {
                let value = self.mode;
                self.mode &= !(HIT_TARGET | HIT_MAX);
                value
            }
        }
    }

    fn write(&mut self, reg: TimerReg, data: u16, running: bool) -> bool {
        match reg {
            TimerReg::Mode => {
                *self = Self {
                    mode: IRQ_INACTIVE | (data & WRITABLE),
                    target: self.target,
                    initial_zero: self.target == 0,
                    ..Self::RESET
                };
                false
            }
            TimerReg::Count => {
                if self.shot_fired {
                    self.mode |= IRQ_INACTIVE;
                    self.shot_fired = false;
                }
                self.set_count(data, running)
            }
            TimerReg::Target => {
                if self.target == data {
                    return false;
                }
                self.target = data;
                self.initial_zero = false;
                self.record(Hits::now(self.count == data), Hits::default())
            }
        }
    }

    fn set_count(&mut self, data: u16, running: bool) -> bool {
        let changed = self.count != data;
        let target = data == self.target && (changed || self.initial_zero);
        let max = running && changed && data == u16::MAX;
        self.count = data;
        self.hold_zero = false;
        self.initial_zero = false;
        self.record(Hits::now(target), Hits::now(max))
    }

    fn series(&self, clock: Clock) -> (Series, Series) {
        if self.mode & RESET_AT_TARGET == 0 {
            return (
                Series::wrapping(self.count, self.target),
                Series::wrapping(self.count, u16::MAX),
            );
        }
        let count = u32::from(self.count);
        let target = u32::from(self.target);
        let period = clock.reset_period(self.target);
        let first = if count > target {
            RANGE - count + target
        } else if count < target {
            target - count + u32::from(self.hold_zero)
        } else if target != 0 {
            period
        } else {
            u32::MAX
        };
        let targets = Series { first, period };
        let maxima = if self.target == u16::MAX {
            targets
        } else if count > target && self.count != u16::MAX {
            Series::once(u32::from(u16::MAX) - count)
        } else {
            Series::NEVER
        };
        (targets, maxima)
    }

    fn advance_count(&mut self, ticks: u32, targets: Series) {
        if self.mode & RESET_AT_TARGET == 0 || (self.count > self.target && ticks < targets.first) {
            self.count = self.count.wrapping_add(ticks as u16);
        } else if self.target == 0 {
            self.count = 0;
            self.hold_zero = false;
            self.mode |= HIT_TARGET;
        } else {
            let until_target = if ticks < targets.first {
                targets.first - ticks
            } else {
                let elapsed = (ticks - targets.first) % targets.period;
                if elapsed == 0 {
                    0
                } else {
                    targets.period - elapsed
                }
            };
            self.hold_zero = until_target > u32::from(self.target);
            self.count = u32::from(self.target).saturating_sub(until_target) as u16;
        }
    }

    fn end_sample(&mut self, clock: Clock) {
        if self.mode & TOGGLE == 0 {
            self.mode |= IRQ_INACTIVE;
        }
        if matches!(clock, Clock::HBlank | Clock::Div8)
            && self.mode & RESET_AT_TARGET != 0
            && self.count == self.target
        {
            self.count = 0;
        }
    }

    fn record(&mut self, targets: Hits, maxima: Hits) -> bool {
        if targets.count != 0 {
            self.mode |= HIT_TARGET;
        }
        if maxima.count != 0 {
            self.mode |= HIT_MAX;
        }
        if self.shot_fired {
            return false;
        }
        let mut hits = Hits::default();
        if self.mode & IRQ_TARGET != 0 {
            hits = targets;
        }
        if self.mode & IRQ_MAX != 0 && (self.target != u16::MAX || self.mode & IRQ_TARGET == 0) {
            hits.count += maxima.count;
            hits.at_end |= maxima.at_end;
        }
        if hits.count == 0 {
            return false;
        }
        if self.mode & REPEAT == 0 {
            self.shot_fired = true;
            hits.at_end &= hits.count == 1;
            hits.count = 1;
        }
        let inactive = self.mode & IRQ_INACTIVE != 0;
        if self.mode & TOGGLE != 0 {
            if hits.count & 1 != 0 {
                self.mode ^= IRQ_INACTIVE;
            }
            inactive || hits.count > 1
        } else {
            if hits.at_end {
                self.mode &= !IRQ_INACTIVE;
            }
            inactive
        }
    }

    fn clock(&mut self, ticks: u32, clock: Clock, running: bool) -> bool {
        if ticks == 0 {
            return false;
        }
        self.end_sample(clock);
        if !running {
            return false;
        }
        let (targets, maxima) = self.series(clock);
        let mut target_hits = targets.hits(ticks);
        if self.initial_zero {
            self.initial_zero = false;
            target_hits.count += 1;
            target_hits.at_end |= ticks == 1;
        }
        self.advance_count(ticks, targets);
        self.record(target_hits, maxima.hits(ticks))
    }

    fn next_edge(&self, clock: Clock) -> u32 {
        if self.shot_fired || self.mode & (IRQ_TARGET | IRQ_MAX) == 0 {
            return u32::MAX;
        }
        let (mut targets, mut maxima) = self.series(clock);
        if self.mode & IRQ_TARGET == 0 {
            targets = Series::NEVER;
        } else if self.initial_zero {
            return 1;
        }
        if self.mode & IRQ_MAX == 0 {
            maxima = Series::NEVER;
        }
        let first = targets.first.min(maxima.first);
        if self.mode & (TOGGLE | IRQ_INACTIVE) == TOGGLE {
            targets.after_first(first).min(maxima.after_first(first))
        } else {
            first
        }
    }
}

pub(crate) struct Timers {
    counters: [Counter; 3],
    hblank: bool,
    vblank: bool,
    div8_phase: u32,
}

impl Timers {
    pub(crate) fn new(hblank: bool, vblank: bool) -> Self {
        Self {
            counters: [Counter::RESET; 3],
            hblank,
            vblank,
            div8_phase: 0,
        }
    }

    fn running(&self, index: usize) -> bool {
        let blank = if index == 0 { self.hblank } else { self.vblank };
        self.counters[index].running(index, blank)
    }

    fn irq(index: usize, edge: bool) -> u16 {
        u16::from(edge) << (4 + index)
    }

    pub(crate) fn target(&self, index: usize) -> u16 {
        self.counters[index].target
    }

    /// Project only the requested counter. Vertical events already bound
    /// the burst. Horizontal sync and dot clocks can need an earlier edge.
    pub(crate) fn project_count(
        &self,
        index: usize,
        system: u32,
        raster: &super::raster::Raster,
    ) -> Option<u16> {
        let mut counter = self.counters[index];
        if index == 0 && counter.mode & SYNC != 0 && system >= raster.ticks_to_edge() {
            return None;
        }
        let clock = Clock::select(index, counter.mode);
        let ticks = match clock {
            Clock::System => system,
            Clock::Div8 => (self.div8_phase + system) >> 3,
            Clock::HBlank if system < raster.ticks_to_nth_hblank(1) => 0,
            _ => return None,
        };
        counter.clock(ticks, clock, self.running(index));
        if system != 0
            && (clock == Clock::HBlank
                || (clock == Clock::Div8 && (self.div8_phase + system) & 7 != 0))
        {
            counter.end_sample(clock);
        }
        Some(counter.count)
    }

    pub(crate) fn read(&mut self, index: usize, reg: TimerReg) -> u16 {
        self.counters[index].read(reg)
    }

    pub(crate) fn write(&mut self, index: usize, reg: TimerReg, data: u16) -> u16 {
        let running = self.running(index);
        Self::irq(index, self.counters[index].write(reg, data, running))
    }

    pub(crate) fn advance(&mut self, system: u32, dots: u32) -> u16 {
        let phase = self.div8_phase + (system & 7);
        let divided = (system >> 3) + (phase >> 3);
        self.div8_phase = phase & 7;
        let mut events = 0;
        for index in 0..3 {
            let running = self.running(index);
            let counter = &mut self.counters[index];
            let clock = Clock::select(index, counter.mode);
            let ticks = match clock {
                Clock::System => system,
                Clock::Dots => dots,
                Clock::HBlank => 0,
                Clock::Div8 => divided,
            };
            events |= Self::irq(index, counter.clock(ticks, clock, running));
            let past_sample =
                clock == Clock::HBlank || (clock == Clock::Div8 && self.div8_phase != 0);
            if system != 0 && past_sample {
                counter.end_sample(clock);
            }
        }
        events
    }

    pub(crate) fn hblank(&mut self, active: bool) -> u16 {
        let rising = active && !self.hblank;
        self.hblank = active;
        if !rising {
            return 0;
        }
        let mut events = Self::irq(0, self.counters[0].blank_entry());
        if self.counters[1].mode & EXTERNAL != 0 {
            let running = self.running(1);
            events |= Self::irq(1, self.counters[1].clock(1, Clock::HBlank, running));
        }
        events
    }

    pub(crate) fn vblank(&mut self, active: bool) -> u16 {
        let rising = active && !self.vblank;
        self.vblank = active;
        Self::irq(1, rising && self.counters[1].blank_entry())
    }

    #[cfg(test)]
    fn irq_horizon(&self, mask: u16) -> u32 {
        self.horizon(mask, None)
    }

    pub(crate) fn horizon(&self, mask: u16, raster: Option<&super::raster::Raster>) -> u32 {
        let mut earliest = u32::MAX;
        for (index, counter) in self.counters.iter().enumerate() {
            if mask & Self::irq(index, true) == 0 {
                continue;
            }
            if index == 0
                && counter.mode & SYNC != 0
                && let Some(beam) = raster
            {
                earliest = earliest.min(beam.ticks_to_edge());
            }
            if !self.running(index) {
                continue;
            }
            let clock = Clock::select(index, counter.mode);
            if clock == Clock::HBlank && raster.is_none() {
                continue;
            }
            let ticks = counter.next_edge(clock);
            if ticks != u32::MAX {
                let cpu = match (clock, raster) {
                    (Clock::Div8, _) => ticks * 8 - self.div8_phase,
                    (Clock::Dots, Some(beam)) => beam.dot_horizon(ticks),
                    (Clock::HBlank, Some(beam)) => beam.ticks_to_nth_hblank(ticks),
                    _ => ticks,
                };
                earliest = earliest.min(cpu);
            }
        }
        earliest
    }
}

emu_common::state_fields!(
    Counter,
    count,
    target,
    mode,
    hold_zero,
    initial_zero,
    shot_fired,
    sync_released
);

emu_common::state_fields!(Timers, counters, hblank, vblank, div8_phase ; |s| s.div8_phase < 8);
