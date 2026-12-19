use core::ops::Range;

use super::cost::{self, Meter, Pixels};
use super::{PolygonOp, VRAM_WIDTH, Y_MASK, signed11};

#[cfg(test)]
mod tests;

const FRACTION_BITS: u32 = 12;
const ONE: i64 = 1 << FRACTION_BITS;

#[derive(Clone, Copy, Default)]
pub(super) struct Vertex {
    x: i32,
    y: i32,
    color: u32,
    uv: u16,
}

impl Vertex {
    pub(super) fn new(xy: u32, color: u32) -> Self {
        Self {
            x: signed11(xy),
            y: signed11(xy >> 16),
            color,
            uv: 0,
        }
    }

    pub(super) fn with_uv(mut self, word: u32) -> Self {
        self.uv = word as u16;
        self
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Drawing {
    pub(super) top_left: u32,
    pub(super) bottom_right: u32,
    pub(super) offset: u32,
    /// In a 480-line field with E1 bit 10 clear, the parity of the rows on
    /// display, which drawing leaves alone.
    pub(super) skip: Option<bool>,
}

impl Drawing {
    /// Whether drawing leaves row `y` alone.
    pub(super) fn skips(&self, y: i32) -> bool {
        self.skip == Some(y & 1 != 0)
    }
}

struct Edge {
    x: i32,
    step: i32,
    remainder: i32,
    error: i32,
    height: i32,
}

impl Edge {
    fn at(a: Vertex, b: Vertex, y: i32) -> Self {
        let height = b.y - a.y;
        let width = b.x - a.x;
        let divide = |n: i32| (n.div_euclid(height), n.rem_euclid(height));
        let (step, remainder) = divide(width);
        let (offset, error) = if y == a.y {
            (0, height - 1)
        } else {
            divide((y - a.y) * width + height - 1)
        };
        Self {
            x: a.x + offset,
            step,
            remainder,
            error,
            height,
        }
    }

    fn advance(&mut self) {
        self.x += self.step;
        self.error += self.remainder;
        if self.error >= self.height {
            self.x += 1;
            self.error -= self.height;
        }
    }
}

struct Gradient<const N: usize> {
    base: [i64; N],
    dx: [i64; N],
    dy: [i64; N],
    row: i32,
}

impl<const N: usize> Gradient<N> {
    fn new([a, b, c]: [Vertex; 3], area: i32, attribute: impl Fn(Vertex) -> u32) -> Self {
        let anchor = [a, b, c].into_iter().min_by_key(|v| (v.x, v.y)).unwrap();
        let mut plane = Self {
            base: [0; N],
            dx: [0; N],
            dy: [0; N],
            row: 0,
        };
        for i in 0..N {
            let component = |v| ((attribute(v) >> (8 * i)) & 0xff) as i32;
            let ab = component(b) - component(a);
            let ac = component(c) - component(a);
            let slope = |n: i32| i64::from(n) * ONE / i64::from(area);
            plane.dx[i] = slope(ab * (c.y - a.y) - ac * (b.y - a.y));
            plane.dy[i] = slope((b.x - a.x) * ac - (c.x - a.x) * ab);
            plane.base[i] = i64::from(component(anchor)) * ONE + ONE / 2
                - plane.dx[i] * i64::from(anchor.x)
                - plane.dy[i] * i64::from(anchor.y);
        }
        plane
    }

    fn at(&mut self, x: i32, y: i32) -> [i64; N] {
        let delta = y - self.row;
        self.row = y;
        for i in 0..N {
            // Interlaced and clipped rows can leave a gap.
            self.base[i] += if delta == 1 {
                self.dy[i]
            } else {
                self.dy[i] * i64::from(delta)
            };
        }
        core::array::from_fn(|i| self.base[i] + self.dx[i] * i64::from(x))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Style {
    op: PolygonOp,
    mode: u32,
    mask: u32,
}
impl Style {
    pub(super) fn new(op: PolygonOp, mode: u32, mask: u32) -> Self {
        Self { op, mode, mask }
    }
    fn pixels(self) -> Pixels {
        Pixels {
            reads: self.op.0 & 2 != 0 || self.mask & 2 != 0,
            shaded: self.op.gouraud() || self.op.textured(),
        }
    }
}

impl Drawing {
    pub(super) fn bounds(&self) -> ((i32, i32), (i32, i32)) {
        let corner = |word: u32| ((word & 0x3ff) as i32, ((word >> 10) & 0x3ff) as i32);
        (corner(self.top_left), corner(self.bottom_right))
    }

    pub(super) fn draw(
        &self,
        hw: &mut super::Submission,
        vram: &mut [u16],
        vertices: [Vertex; 3],
        style: Style,
        meter: &mut Meter,
    ) -> u32 {
        use super::raster;
        let setup_start = hw.triangle_setup_ns.map(|_| std::time::Instant::now());
        let textured = style.op.textured();
        let raw = textured && style.op.0 & 1 != 0;
        let gouraud = style.op.gouraud() && !raw;
        hw.batch.flags = (u32::from(textured) * raster::TEXTURED)
            | (u32::from(raw) * raster::RAW)
            | (u32::from(style.op.0 & 2 != 0) * raster::SEMI)
            | (u32::from(style.mode & (1 << 9) != 0 && !raw && (textured || gouraud))
                * raster::DITHER);
        let flat: [i32; 3] =
            core::array::from_fn(|i| (((vertices[0].color >> (8 * i)) & 255) << 12) as i32);
        // The packet opcode shares the high byte with the first color.
        // Keep Gouraud timing and dithering even when the plane is flat.
        let [a, b, c] = vertices.map(|v| v.color & 0xff_ffff);
        let gradient = gouraud && (a != b || a != c);
        let work = if !gradient && !textured {
            self.rasterize(
                vertices,
                style,
                meter,
                |_, _| (),
                |_, _, _, range| {
                    let mut span = super::Span::new(range.start, range.len());
                    span.base[..3].copy_from_slice(&flat);
                    hw.batch.push(span);
                },
            )
        } else {
            self.rasterize(
                vertices,
                style,
                meter,
                |v, area| {
                    (
                        gradient.then(|| Gradient::<3>::new(v, area, |p| p.color)),
                        textured.then(|| Gradient::<2>::new(v, area, |p| p.uv.into())),
                    )
                },
                |(rgb, uv), x, y, range| {
                    let mut span = super::Span::new(range.start, range.len());
                    span.base[..3].copy_from_slice(&flat);
                    if let Some(rgb) = rgb {
                        span.base[..3].copy_from_slice(&rgb.at(x, y).map(|c| c as i32));
                        span.step[..3].copy_from_slice(&rgb.dx.map(|c| c as i32));
                    }
                    if let Some(uv) = uv {
                        span.base[3..].copy_from_slice(&uv.at(x, y).map(|c| c as i32));
                        span.step[3..].copy_from_slice(&uv.dx.map(|c| c as i32));
                    }
                    hw.batch.push(span);
                },
            )
        };
        if let (Some(start), Some(total)) = (setup_start, &mut hw.triangle_setup_ns) {
            *total += start.elapsed().as_nanos() as u64;
        }
        let pixels = style.pixels();
        #[cfg(feature = "gpu-timing")]
        if textured && hw.time_texture(vram, true, pixels.reads, meter) {
            return work;
        }
        hw.submit(vram);
        for row in &hw.batch.rows[..hw.batch.count as usize] {
            meter.add(cost::polygon_row(
                pixels,
                row.length - row.transparent,
                row.transparent,
            ));
        }
        if textured {
            meter.add(cost::texture(
                cost::TextureLoads {
                    lines: hw.batch.misses,
                    clut_entries: hw.batch.palette_entries,
                },
                hw.batch.mode & (1 << 8) == 0,
                true,
                pixels.reads,
            ));
        }
        work
    }

    fn rasterize<A>(
        &self,
        mut vertices: [Vertex; 3],
        style: Style,
        meter: &mut Meter,
        setup: impl FnOnce([Vertex; 3], i32) -> A,
        mut span: impl FnMut(&mut A, i32, i32, Range<usize>),
    ) -> u32 {
        for (i, j) in [(0, 1), (1, 2), (0, 1)] {
            let (a, b) = (vertices[i], vertices[j]);
            if (a.y, a.x) > (b.y, b.x) {
                vertices.swap(i, j);
            }
        }
        let [a, b, c] = vertices;
        let min_x = a.x.min(b.x).min(c.x);
        let max_x = a.x.max(b.x).max(c.x);
        if max_x - min_x >= 1024 || c.y - a.y >= 512 {
            return 0;
        }
        meter.add(cost::polygon_setup(style.op.gouraud(), style.op.textured()));
        let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        if area == 0 {
            return 0;
        }

        let translate = |min: i32, offset| signed11((min + signed11(offset)) as u32) - min;
        let dx = translate(min_x, self.offset);
        let dy = translate(a.y, self.offset >> 11);
        let ((x0, y0), (x1, y1)) = self.bounds();
        let walked = ((c.y + dy).min(y1 + 1) - (a.y + dy)).max(0) as u32;
        if x0 > x1
            || y0 > y1
            || min_x + dx > x1
            || max_x + dx <= x0
            || a.y + dy > y1
            || c.y + dy <= y0
        {
            meter.add(cost::empty_rows(walked));
            return 0;
        }
        for v in &mut vertices {
            v.x += dx;
            v.y += dy;
        }
        let mut attributes = setup(vertices, area);
        let [a, b, c] = vertices;
        let mut work = 0;
        let mut drawn_rows = 0;
        for (start, end) in [(a, b), (b, c)] {
            let first = start.y.max(y0);
            let limit = end.y.min(y1 + 1);
            if first >= limit {
                continue;
            }
            let mut long = Edge::at(a, c, first);
            let mut short = Edge::at(start, end, first);
            for y in first..limit {
                let left = long.x.min(short.x).max(x0);
                let right = long.x.max(short.x).min(x1 + 1);
                if left < right && !self.skips(y) {
                    let base = (y as usize & Y_MASK) * VRAM_WIDTH;
                    let width = (right - left) as u32;
                    span(
                        &mut attributes,
                        left,
                        y,
                        base + left as usize..base + right as usize,
                    );
                    work += width;
                    drawn_rows += 1;
                }
                long.advance();
                short.advance();
            }
        }
        meter.add(cost::empty_rows(walked - drawn_rows));
        work
    }
}

emu_common::state_fields!(
    Vertex,
    x, y, color, uv;
    |s| (-1024..=1023).contains(&s.x) && (-1024..=1023).contains(&s.y)
);

emu_common::state_fields!(Drawing, top_left, bottom_right, offset, skip);
