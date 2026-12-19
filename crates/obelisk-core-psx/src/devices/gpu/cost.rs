//! GPU drawing time, fitted to the SCPH-5501 gputime captures
//! (<https://psx.wiki/tests/gpu-command-timing/>).
//!
//! Each captured figure counts system clock cycles from the first GP0 store
//! until GPUSTAT bit 26 reads set. About 108 cycles of it are the timer and
//! the first poll, each stored word adds about 14, and later polls come about
//! 60 cycles apart. The constants below model only what remains: the time
//! the GPU spends after it takes a command's last word. Costs accumulate in
//! sixty-fourths of a tick and round once per command.

/// Sixty-fourths of a system clock tick per tick.
const UNIT: u64 = 64;

/// A row a primitive walks without drawing: above the drawing area,
/// clipped horizontally, or empty (03GRC, 05GTR).
const EMPTY_ROW: u64 = 80;

/// Fills write 16-pixel blocks: 02GFL rows from 16x1 to 1009x256. A
/// zero-width fill still steps through its rows.
const FILL_ROW: u64 = 307;
const FILL_BLOCK: u64 = 65;
const FILL_EMPTY_ROW: u64 = 64;

/// Rectangles (03GRC, 04GRT): a row costs 1.3 plus 0.5 per drawn pixel, but
/// at least about 4.6. Reading the destination, to blend or to check the
/// mask, makes it 6 plus 0.75 per pixel. A transparent texel costs 0.16.
const RECT_ROW: u64 = 83;
const RECT_PIXEL: u64 = 32;
const RECT_ROW_MIN: u64 = 294;
const RECT_READ_ROW: u64 = 384;
const RECT_READ_PIXEL: u64 = 48;
const SKIPPED_PIXEL: u64 = 10;

/// Triangles (05GTR, 06GTT, 07GMK): writing costs 2.1 plus 0.5 per pixel,
/// or 5.4 plus 0.72 when reading the destination. Gouraud or texture
/// interpolation costs 2.5 plus 1 per pixel and runs alongside the writes,
/// so a row takes the longer of the two, and at least 4.5.
const POLYGON_ROW: u64 = 134;
const POLYGON_PIXEL: u64 = 32;
const POLYGON_ROW_MIN: u64 = 288;
const POLYGON_READ_ROW: u64 = 346;
const POLYGON_READ_PIXEL: u64 = 46;
const SHADE_ROW: u64 = 160;
const SHADE_PIXEL: u64 = 64;
const GOURAUD_SETUP: u64 = 110 * UNIT;
const TEXTURE_SETUP: u64 = 90 * UNIT;
const GOURAUD_TEXTURE_SETUP: u64 = 166 * UNIT;

/// A texture cache line fill: about 9.4 cycles for 15-bit texels and 10 for
/// indexed ones under a rectangle, and 8.7 for either under a triangle,
/// whose slower interpolation hides part of it. Reading the destination adds
/// 0.7 or 2.
const RECT_MISS_DIRECT: u64 = 602;
const RECT_MISS_INDEXED: u64 = 640;
const POLYGON_MISS: u64 = 557;
const RECT_READ_MISS: u64 = 45;
const POLYGON_READ_MISS: u64 = 128;
/// Each CLUT entry loaded: 234 cycles for a 256-entry palette (04GRT).
const CLUT_ENTRY: u64 = 58;

/// Lines (08GLN): 0.92 per pixel along a row and 4.4 for each row reached,
/// 7.6 when reading the destination. Rows outside the drawing area cost
/// nothing; Gouraud setup costs 65 once per command.
const LINE_PIXEL: u64 = 59;
const LINE_ROW: u64 = 282;
const LINE_READ_ROW: u64 = 486;
pub(super) const LINE_GOURAUD_SETUP: u64 = 65 * UNIT;

/// Copies (09GVV) move each row through a 128-pixel buffer: 21 per buffer
/// load plus 1.1 per pixel. The mask check reads the destination, 4.4 per
/// 16 pixels.
const COPY_CHUNK: u64 = 1344;
const COPY_PIXEL: u64 = 70;
const COPY_CHECK_BLOCK: u64 = 282;
const COPY_CHECK_UNIT: usize = 16;

/// Drawing time of the command in progress, in sixty-fourths of a tick.
#[derive(Default)]
pub(super) struct Meter(u64);

impl Meter {
    pub(super) fn add(&mut self, cost: u64) {
        self.0 += cost;
    }

    /// Ends a command, returning its drawing time in whole ticks.
    pub(super) fn take_ticks(&mut self) -> u32 {
        Self::ticks(core::mem::take(&mut self.0))
    }

    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    pub(super) fn units(&self) -> u64 {
        self.0
    }

    pub(super) fn ticks(units: u64) -> u32 {
        let ticks = (units + UNIT / 2) / UNIT;
        ticks.min(u64::from(u32::MAX)) as u32
    }
}

pub(super) fn empty_rows(rows: u32) -> u64 {
    EMPTY_ROW * u64::from(rows)
}

pub(super) fn fill(width: usize, height: usize) -> u64 {
    let row = if width == 0 {
        FILL_EMPTY_ROW
    } else {
        FILL_ROW + FILL_BLOCK * (width / 16) as u64
    };
    row * height as u64
}

/// What a textured or untextured primitive does with each pixel.
#[derive(Clone, Copy)]
pub(super) struct Pixels {
    /// Blending or the mask check reads the destination.
    pub(super) reads: bool,
    /// Gouraud color or texture coordinates are interpolated (triangles).
    pub(super) shaded: bool,
}

pub(super) fn rect_row(pixels: Pixels, drawn: u32, skipped: u32) -> u64 {
    let (drawn, skipped) = (u64::from(drawn), u64::from(skipped));
    let write = if pixels.reads {
        RECT_READ_ROW + RECT_READ_PIXEL * drawn
    } else {
        RECT_ROW + RECT_PIXEL * drawn
    };
    (write + SKIPPED_PIXEL * skipped).max(RECT_ROW_MIN)
}

pub(super) fn polygon_row(pixels: Pixels, drawn: u32, skipped: u32) -> u64 {
    let (drawn, skipped) = (u64::from(drawn), u64::from(skipped));
    let write = if pixels.reads {
        POLYGON_READ_ROW + POLYGON_READ_PIXEL * drawn
    } else {
        POLYGON_ROW + POLYGON_PIXEL * drawn
    };
    let shade = if pixels.shaded {
        SHADE_ROW + SHADE_PIXEL * (drawn + skipped)
    } else {
        0
    };
    (write + SKIPPED_PIXEL * skipped)
        .max(shade)
        .max(POLYGON_ROW_MIN)
}

/// Coefficients for the native texture timing kernels, in the same 1/64
/// ticks as the reference meter. A command is rounded only after setup,
/// clipped rows, cache loads and visible rows have all been added.
#[cfg(feature = "gpu-timing")]
pub(super) fn native_texture_rates(polygon: bool, indexed: bool, reads: bool) -> [u32; 8] {
    let (base, pixel, minimum, shade, shade_pixel) = match (polygon, reads) {
        (true, true) => (
            POLYGON_READ_ROW,
            POLYGON_READ_PIXEL,
            POLYGON_ROW_MIN,
            SHADE_ROW,
            SHADE_PIXEL,
        ),
        (true, false) => (
            POLYGON_ROW,
            POLYGON_PIXEL,
            POLYGON_ROW_MIN,
            SHADE_ROW,
            SHADE_PIXEL,
        ),
        (false, true) => (RECT_READ_ROW, RECT_READ_PIXEL, RECT_ROW_MIN, 0, 0),
        (false, false) => (RECT_ROW, RECT_PIXEL, RECT_ROW_MIN, 0, 0),
    };
    let miss = texture(
        TextureLoads {
            lines: 1,
            clut_entries: 0,
        },
        indexed,
        polygon,
        reads,
    );
    [
        base,
        pixel,
        SKIPPED_PIXEL,
        minimum,
        shade,
        shade_pixel,
        miss,
        CLUT_ENTRY,
    ]
    .map(|v| v as u32)
}

pub(super) fn polygon_setup(gouraud: bool, textured: bool) -> u64 {
    match (gouraud, textured) {
        (false, false) => 0,
        (true, false) => GOURAUD_SETUP,
        (false, true) => TEXTURE_SETUP,
        (true, true) => GOURAUD_TEXTURE_SETUP,
    }
}

/// Texture cache line fills and CLUT entries loaded by one primitive.
#[derive(Clone, Copy, Default)]
pub(super) struct TextureLoads {
    pub(super) lines: u32,
    pub(super) clut_entries: u32,
}

pub(super) fn texture(loads: TextureLoads, indexed: bool, polygon: bool, reads: bool) -> u64 {
    let mut line = match (polygon, indexed) {
        (true, _) => POLYGON_MISS,
        (false, true) => RECT_MISS_INDEXED,
        (false, false) => RECT_MISS_DIRECT,
    };
    if reads {
        line += if polygon {
            POLYGON_READ_MISS
        } else {
            RECT_READ_MISS
        };
    }
    line * u64::from(loads.lines) + CLUT_ENTRY * u64::from(loads.clut_entries)
}

/// One line pixel inside the drawing area's rows: a pixel that starts a row
/// costs a row, a later pixel on the same row costs a step.
pub(super) fn line_pixel(new_row: bool, reads: bool) -> u64 {
    match (new_row, reads) {
        (false, _) => LINE_PIXEL,
        (true, false) => LINE_ROW,
        (true, true) => LINE_READ_ROW,
    }
}

pub(super) fn copy_row(width: usize, chunk: usize, check: bool) -> u64 {
    let check = if check {
        COPY_CHECK_BLOCK * width.div_ceil(COPY_CHECK_UNIT) as u64
    } else {
        0
    };
    COPY_CHUNK * width.div_ceil(chunk) as u64 + COPY_PIXEL * width as u64 + check
}

emu_common::state_fields!(Meter, 0 ; |s| s.0 < (1 << 60));
