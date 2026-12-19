#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) const FIELD_RATE_NUM: u32 = 1_431_818;
#[cfg(test)]
pub(crate) const FIELD_RATE_DEN: u32 = 23_933;

const CPU_TICK: u64 = 715_909;
const HALF_GPU_TICK: u64 = 225_792;
const GPU_TICK: u64 = 2 * HALF_GPU_TICK;
/// The GPU clock in half ticks per second: 2 x 53,693,175 Hz.
const HALF_GPU_HZ: u64 = 107_386_350;
/// Lines in GPU half ticks: 3,412.5 GPU clocks for NTSC and 3,405 for PAL
/// on the NTSC SCPH-5501 (08SMD). A PAL console's own clock is not modeled.
const NTSC_LINE: u64 = 6_825;
const PAL_LINE: u64 = 6_810;
const H_FIRST: u32 = 0x200;
const H_LAST: u32 = 0xc00;
const H_ACTIVE_START: u64 = H_FIRST as u64 * GPU_TICK;
const H_ACTIVE_END: u64 = H_LAST as u64 * GPU_TICK;
const V_FIRST: u32 = 16;
const V_LAST: u32 = 256;
pub(crate) const H_DISPLAY_RANGE: u32 = H_FIRST | (H_LAST << 12);
pub(crate) const V_DISPLAY_RANGE: u32 = V_FIRST | (V_LAST << 10);

/// One 44.1 kHz audio frame: 768 system clocks.
pub(crate) const AUDIO_FRAME: u64 = 768 * CPU_TICK;
/// The longest field, 314 PAL lines.
pub(crate) const MAX_FIELD: u64 = 314 * PAL_LINE * HALF_GPU_TICK;
/// The picture after reset: 256 by 240 NTSC.
pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 240;
pub const PIXELS: usize = WIDTH * HEIGHT;
/// The scanout buffer holds the largest picture of any display mode.
pub const MAX_PIXELS: usize = MAX_WIDTH * MAX_HEIGHT;
/// The widest frame: 640-pixel mode across a whole NTSC line, rounded down
/// to four pixels.
pub const MAX_WIDTH: usize = ((3_412 / 4 + 2) & !3) as usize;
/// The tallest frame: both 312-line fields of PAL interlace.
pub const MAX_HEIGHT: usize = 2 * 312;

/// The display settings of GP1(06h), (07h) and (08h). The GPU holds the
/// written values; the raster takes them at the start of each field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Video {
    /// GP1(08h) bits 0-6.
    pub(crate) mode: u8,
    /// GP1(06h): X1 in bits 0-11 and X2 in bits 12-23, in GPU clocks.
    pub(crate) h_range: u32,
    /// GP1(07h): Y1 in bits 0-9 and Y2 in bits 10-19, in lines.
    pub(crate) v_range: u32,
}

impl Default for Video {
    fn default() -> Self {
        Self::RESET
    }
}

impl Video {
    pub(crate) const RESET: Self = Self {
        mode: 0,
        h_range: H_DISPLAY_RANGE,
        v_range: V_DISPLAY_RANGE,
    };

    fn pal(self) -> bool {
        self.mode & 0x08 != 0
    }

    pub(crate) fn interlace(self) -> bool {
        self.mode & 0x20 != 0
    }

    /// 480-line interlace: each field shows every other row.
    pub(crate) fn double(self) -> bool {
        self.mode & 0x24 == 0x24
    }

    pub(crate) fn depth24(self) -> bool {
        self.mode & 0x10 != 0
    }

    /// GPU clocks per dot for widths 256, 320, 512, 640 and 368.
    pub(crate) fn divider(self) -> u32 {
        if self.mode & 0x40 != 0 {
            7
        } else {
            [10, 8, 5, 4][usize::from(self.mode & 3)]
        }
    }

    fn line_half_ticks(self) -> u64 {
        if self.pal() { PAL_LINE } else { NTSC_LINE }
    }

    /// Displayed VRAM row parity relative to GP1(05h). In 480i this is
    /// opposite GPUSTAT.13, the pair of bits OpenBIOS polls to flip buffers.
    pub(crate) fn display_field(self, long: bool) -> Option<bool> {
        self.double().then_some(!long)
    }

    /// Lines in a field. Interlace alternates a short field (262 or 312
    /// lines, GPUSTAT bit 13 clear) with a long one.
    fn lines(self, long: bool) -> u16 {
        match (self.pal(), self.interlace()) {
            (false, false) => 263,
            (true, false) => 314,
            (false, true) => 262 + u16::from(long),
            (true, true) => 312 + u16::from(long),
        }
    }

    /// The active lines `[top, bottom)` of a field, clamped so that at least
    /// its last line is in VBlank.
    fn active(self, lines: u16) -> (u16, u16) {
        let bottom = ((self.v_range >> 10) as u16 & 0x3ff).min(lines - 1);
        ((self.v_range as u16 & 0x3ff).min(bottom), bottom)
    }

    /// Fields per second; an interlaced mode averages its two fields.
    pub(crate) fn field_rate(self) -> f64 {
        let short = u64::from(self.lines(false));
        let half_lines = if self.interlace() {
            2 * short + 1
        } else {
            2 * short
        };
        (2 * HALF_GPU_HZ) as f64 / (self.line_half_ticks() * half_lines) as f64
    }

    /// Visible pixels per line: `((X2 - X1) / divider + 2) & !3`, with X2
    /// clamped to the end of the line.
    pub(crate) fn width(self) -> usize {
        let x1 = self.h_range & 0xfff;
        let x2 = ((self.h_range >> 12) & 0xfff).min((self.line_half_ticks() / 2) as u32);
        (x2.saturating_sub(x1) / self.divider() + 2) as usize & !3
    }
}

/// What GPUSTAT bits 13 and 31 report at the beam position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Beam {
    /// Bit 13: the interlace field, set on a long field and without interlace.
    pub(crate) field: bool,
    /// Outside VBlank, the parity of the row on display relative to the
    /// display start: per line, or per field in 480-line interlace.
    pub(crate) row: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Event {
    Clocks { system: u32, dots: u32 },
    HBlank(bool),
    VBlank(bool),
}

pub(crate) struct Raster {
    x_subticks: u64,
    line: u16,
    /// The mode of the field in progress and the mode the next field takes.
    video: Video,
    pending: Video,
    /// Whether the field in progress is the long one of an interlaced pair.
    long: bool,
    lines: u16,
    line_len: u64,
    dot: u64,
    top: u16,
    bottom: u16,
}

impl Default for Raster {
    fn default() -> Self {
        Self::new(Video::RESET)
    }
}

impl Raster {
    pub(crate) fn new(video: Video) -> Self {
        let mut raster = Self {
            x_subticks: 0,
            line: 0,
            video,
            pending: video,
            long: false,
            lines: 0,
            line_len: 0,
            dot: 0,
            top: 0,
            bottom: 0,
        };
        raster.derive();
        raster
    }

    fn derive(&mut self) {
        self.lines = self.video.lines(self.long);
        self.line_len = self.video.line_half_ticks() * HALF_GPU_TICK;
        self.dot = u64::from(self.video.divider()) * GPU_TICK;
        (self.top, self.bottom) = self.video.active(self.lines);
    }

    /// The next field alternates parity while interlace stays on. Turning
    /// interlace on starts with the short field, as every interlaced 08SMD
    /// row did.
    fn next_field(&self) -> (Video, bool) {
        let long = self.pending.interlace() && self.video.interlace() && !self.long;
        (self.pending, long)
    }

    fn next_line_blank(&self) -> bool {
        if self.line + 1 < self.lines {
            !(self.top..self.bottom).contains(&(self.line + 1))
        } else {
            let (video, long) = self.next_field();
            let (top, bottom) = video.active(video.lines(long));
            top != 0 || bottom == 0
        }
    }

    fn next_edge(&self) -> (u64, Event) {
        let (x, event) = if self.x_subticks < H_ACTIVE_START {
            (H_ACTIVE_START, Event::HBlank(false))
        } else if self.x_subticks < H_ACTIVE_END {
            (H_ACTIVE_END, Event::HBlank(true))
        } else {
            let blank = self.next_line_blank();
            if blank == self.vblank() {
                (self.line_len + H_ACTIVE_START, Event::HBlank(false))
            } else {
                (self.line_len, Event::VBlank(blank))
            }
        };
        (x - self.x_subticks, event)
    }

    pub(crate) fn advance(&mut self, cycles: u32, mut emit: impl FnMut(Event)) {
        let duration = u64::from(cycles) * CPU_TICK;
        let mut elapsed = 0;
        while elapsed < duration {
            let (to_edge, edge) = self.next_edge();
            let span = to_edge.min(duration - elapsed);
            let end = elapsed + span;
            let system = (end / CPU_TICK - elapsed / CPU_TICK) as u32;
            elapsed = end;

            let dots_before = self.x_subticks / self.dot;
            self.x_subticks += span;
            let mut line_dots = 0;
            if self.x_subticks >= self.line_len {
                // Dots restart at each line origin (08SMD: 16 lines of 640
                // pixels counted 16 x 853, not 16 x 853.125).
                line_dots = self.line_len / self.dot;
                self.x_subticks -= self.line_len;
                self.line += 1;
                if self.line == self.lines {
                    self.line = 0;
                    (self.video, self.long) = self.next_field();
                    self.derive();
                }
            }
            let dots = (line_dots + self.x_subticks / self.dot - dots_before) as u32;
            if system != 0 || dots != 0 {
                emit(Event::Clocks { system, dots });
            }
            if span == to_edge {
                emit(edge);
            }
        }
    }

    /// Takes effect at the start of the next field.
    pub(crate) fn set_video(&mut self, video: Video) {
        self.pending = video;
    }

    pub(crate) fn pending(&self) -> Video {
        self.pending
    }

    /// The mode of the field in progress.
    pub(crate) fn video(&self) -> Video {
        self.video
    }

    /// The length of the field in progress, in subticks.
    pub(crate) fn field_subticks(&self) -> u64 {
        u64::from(self.lines) * self.line_len
    }

    /// Visible lines of the field in progress, doubled in 480-line interlace.
    pub(crate) fn height(&self) -> usize {
        usize::from(self.bottom - self.top) << u8::from(self.video.double())
    }

    pub(crate) fn beam(&self) -> Beam {
        let row = (!self.vblank()).then(|| {
            self.video
                .display_field(self.long)
                .unwrap_or((self.line - self.top) & 1 != 0)
        });
        Beam {
            field: !self.video.interlace() || self.long,
            row,
        }
    }

    #[cfg(feature = "geometry-timing")]
    pub(crate) fn ticks_to_line_end(&self) -> u32 {
        (self.line_len - self.x_subticks).div_ceil(CPU_TICK) as u32
    }

    /// Drawing starts protecting the upcoming field at the *leading* edge
    /// of VBlank. The line counter and GPUSTAT.13 still belong to this field.
    pub(crate) fn drawing_field_edge(&self) -> Option<(u32, bool)> {
        if !self.video.double() || self.top == self.bottom || self.line >= self.bottom {
            return None;
        }
        let remaining = u64::from(self.bottom - self.line) * self.line_len - self.x_subticks;
        let next_odd = self.long;
        Some((remaining.div_ceil(CPU_TICK) as u32, next_odd))
    }

    pub(crate) fn ticks_to_field_end(&self) -> u32 {
        let remaining = u64::from(self.lines - self.line) * self.line_len - self.x_subticks;
        remaining.div_ceil(CPU_TICK) as u32
    }

    pub(crate) fn ticks_to_nth_hblank(&self, n: u32) -> u32 {
        let lines = u64::from(n - 1) + u64::from(self.x_subticks >= H_ACTIVE_END);
        ((lines * self.line_len + H_ACTIVE_END - self.x_subticks).div_ceil(CPU_TICK)) as u32
    }

    pub(crate) fn dot_horizon(&self, n: u32) -> u32 {
        // The first dot may arrive on the very next tick.
        ((u64::from(n - 1) * self.dot / CPU_TICK) as u32).max(1)
    }

    pub(crate) fn final_hblank(&self) -> bool {
        self.line + 1 == self.lines && self.x_subticks >= H_ACTIVE_END
    }

    pub(crate) fn ticks_to_vblank_or_field_end(&self) -> u32 {
        // Preserve the last horizontal edge and queued clocks in field-boundary saves.
        if self.line + 1 == self.lines {
            return self.ticks_to_edge();
        }
        let vertical = if self.line < self.top {
            self.top
        } else if self.line < self.bottom {
            self.bottom
        } else {
            self.lines
        };
        let end = u64::from(self.lines - self.line - 1) * self.line_len + H_ACTIVE_END;
        let boundary = (u64::from(vertical - self.line) * self.line_len).min(end);
        (boundary - self.x_subticks).div_ceil(CPU_TICK) as u32
    }

    pub(crate) fn ticks_to_edge(&self) -> u32 {
        self.next_edge().0.div_ceil(CPU_TICK) as u32
    }

    pub(crate) fn hblank(&self) -> bool {
        !(H_ACTIVE_START..H_ACTIVE_END).contains(&self.x_subticks)
    }

    pub(crate) fn vblank(&self) -> bool {
        !(self.top..self.bottom).contains(&self.line)
    }

    #[cfg(test)]
    pub(crate) fn line(&self) -> u16 {
        self.line
    }
}

emu_common::state_fields!(Video, mode, h_range, v_range);

impl emu_common::state::State for Raster {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.x_subticks.state(stream)?;
        self.line.state(stream)?;
        self.video.state(stream)?;
        self.pending.state(stream)?;
        self.long.state(stream)?;
        if stream.reading() {
            self.derive();
        }
        if stream.reading() && !(self.line < self.lines && self.x_subticks < self.line_len) {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}
