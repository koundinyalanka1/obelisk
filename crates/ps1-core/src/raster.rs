#[cfg(test)]
mod tests;

pub const FIELD_RATE_NUM: u32 = 1_431_818;
pub const FIELD_RATE_DEN: u32 = 23_933;

const CPU_TICK: u64 = 715_909;
const HALF_GPU_TICK: u64 = 225_792;
const GPU_TICK: u64 = 2 * HALF_GPU_TICK;
const DOT: u64 = 10 * GPU_TICK;
const LINE: u64 = 6_825 * HALF_GPU_TICK;
const H_FIRST: u32 = 0x200;
const H_LAST: u32 = 0xc00;
const H_ACTIVE_START: u64 = H_FIRST as u64 * GPU_TICK;
const H_ACTIVE_END: u64 = H_LAST as u64 * GPU_TICK;
const V_ACTIVE_START: u16 = 16;
const V_ACTIVE_END: u16 = 256;
pub(super) const H_DISPLAY_RANGE: u32 = H_FIRST | (H_LAST << 12);
pub(super) const V_DISPLAY_RANGE: u32 = V_ACTIVE_START as u32 | ((V_ACTIVE_END as u32) << 10);
const FIELD_LINES: u16 = 263;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Clocks { system: u32, dots: u32 },
    HBlank(bool),
    VBlank(bool),
}

#[derive(Default)]
pub(super) struct Raster {
    x_subticks: u64,
    line: u16,
}

impl Raster {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn next_edge(&self) -> (u64, Event) {
        let (x, event) = if self.x_subticks < H_ACTIVE_START {
            (H_ACTIVE_START, Event::HBlank(false))
        } else if self.x_subticks < H_ACTIVE_END {
            (H_ACTIVE_END, Event::HBlank(true))
        } else {
            match self.line + 1 {
                V_ACTIVE_START => (LINE, Event::VBlank(false)),
                V_ACTIVE_END => (LINE, Event::VBlank(true)),
                _ => (LINE + H_ACTIVE_START, Event::HBlank(false)),
            }
        };
        (x - self.x_subticks, event)
    }

    pub(super) fn advance(&mut self, cycles: u32, mut emit: impl FnMut(Event)) {
        let duration = u64::from(cycles) * CPU_TICK;
        let mut elapsed = 0;
        while elapsed < duration {
            let (to_edge, edge) = self.next_edge();
            let span = to_edge.min(duration - elapsed);
            let end = elapsed + span;
            let system = (end / CPU_TICK - elapsed / CPU_TICK) as u32;
            elapsed = end;

            let dots_before = self.x_subticks / DOT;
            self.x_subticks += span;
            let mut line_dots = 0;
            if self.x_subticks >= LINE {
                self.x_subticks -= LINE;
                self.line = (self.line + 1) % FIELD_LINES;
                line_dots = LINE / DOT;
            }
            let dots = (line_dots + self.x_subticks / DOT - dots_before) as u32;
            if system != 0 || dots != 0 {
                emit(Event::Clocks { system, dots });
            }
            if span == to_edge {
                emit(edge);
            }
        }
    }

    pub(super) fn ticks_to_field_end(&self) -> u32 {
        let remaining = u64::from(FIELD_LINES - self.line) * LINE - self.x_subticks;
        remaining.div_ceil(CPU_TICK) as u32
    }

    pub(super) fn ticks_to_edge(&self) -> u32 {
        self.next_edge().0.div_ceil(CPU_TICK) as u32
    }

    pub(super) fn hblank(&self) -> bool {
        !(H_ACTIVE_START..H_ACTIVE_END).contains(&self.x_subticks)
    }

    pub(super) fn vblank(&self) -> bool {
        !(V_ACTIVE_START..V_ACTIVE_END).contains(&self.line)
    }

    pub(super) fn line(&self) -> u16 {
        self.line
    }
}
