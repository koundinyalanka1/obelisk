use core::ops::Range;

use super::color::{PixelWriter, modulate, quantize};
use super::texture::{TextureCache, TexturePage};
use super::{PolygonOp, VRAM_WIDTH, Y_MASK, rgb555};

#[cfg(test)]
mod tests;

const FRACTION_BITS: u32 = 12;
const ONE: i64 = 1 << FRACTION_BITS;
const DITHER: [[i32; 4]; 4] = [
    [-4, 0, -3, 1],
    [2, -2, 3, -1],
    [-3, 1, -4, 0],
    [3, -1, 2, -2],
];

fn signed11(bits: u32) -> i32 {
    ((bits & 0x7ff) as i32 ^ 0x400) - 0x400
}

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
        let numerator = (y - a.y) * width + height - 1;
        Self {
            x: a.x + numerator.div_euclid(height),
            step: width.div_euclid(height),
            remainder: width.rem_euclid(height),
            error: numerator.rem_euclid(height),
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
}

impl<const N: usize> Gradient<N> {
    fn new([a, b, c]: [Vertex; 3], area: i32, attribute: impl Fn(Vertex) -> u32) -> Self {
        let anchor = [a, b, c].into_iter().min_by_key(|v| (v.x, v.y)).unwrap();
        let mut plane = Self {
            base: [0; N],
            dx: [0; N],
            dy: [0; N],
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

    fn at(&self, x: i32, y: i32) -> [i64; N] {
        core::array::from_fn(|i| {
            self.base[i] + self.dx[i] * i64::from(x) + self.dy[i] * i64::from(y)
        })
    }

    fn samples(&self, x: i32, y: i32) -> impl Iterator<Item = [i32; N]> {
        let mut values = self.at(x, y);
        core::iter::from_fn(move || {
            let sample = values.map(|v| (v >> FRACTION_BITS) as i32);
            for (v, step) in values.iter_mut().zip(self.dx) {
                *v += step;
            }
            Some(sample)
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Style {
    op: PolygonOp,
    writer: PixelWriter,
    dither: bool,
}

impl Style {
    pub(super) fn new(op: PolygonOp, mode: u32, mask: u32) -> Self {
        Self {
            op,
            writer: PixelWriter::new(op.0 & 2 != 0, mode, mask),
            dither: mode & (1 << 9) != 0,
        }
    }

    fn dither_row(self, y: i32) -> [i32; 4] {
        if self.dither {
            DITHER[y as usize & 3]
        } else {
            [0; 4]
        }
    }
}

struct Paint {
    flat: u16,
    gradient: Option<Gradient<3>>,
    style: Style,
}

impl Paint {
    fn span(&self, dst: &mut [u16], x: i32, y: i32) {
        let Some(plane) = &self.gradient else {
            self.style.writer.solid_span(dst, self.flat);
            return;
        };
        let row = self.style.dither_row(y);
        for (i, (dst, rgb)) in dst.iter_mut().zip(plane.samples(x, y)).enumerate() {
            self.style
                .writer
                .store(dst, quantize(rgb, row[(x as usize + i) & 3]), true);
        }
    }
}

struct TextureSpan<'a> {
    page: TexturePage,
    cache: &'a mut TextureCache,
    vram: &'a mut [u16],
    writer: PixelWriter,
}

impl TextureSpan<'_> {
    fn draw<C: Iterator>(
        &mut self,
        range: Range<usize>,
        uvs: impl Iterator<Item = [i32; 2]>,
        colors: C,
        shade: impl Fn(u16, C::Item, usize) -> u16,
    ) {
        for ((i, [u, v]), color) in range.zip(uvs).zip(colors) {
            let texel = self.page.sample(self.vram, self.cache, u as u8, v as u8);
            // Transparent zero is tested *before* modulation. A nonzero
            // texel modulated to black still writes and may still blend.
            if texel != 0 {
                self.writer.store(
                    &mut self.vram[i],
                    shade(texel, color, i & 3),
                    texel & 0x8000 != 0,
                );
            }
        }
    }
}

impl Drawing {
    pub(super) fn triangle(&self, vram: &mut [u16], vertices: [Vertex; 3], style: Style) -> u32 {
        self.rasterize(
            vertices,
            |v, area| Paint {
                flat: rgb555(vertices[0].color),
                gradient: style
                    .op
                    .gouraud()
                    .then(|| Gradient::new(v, area, |p| p.color)),
                style,
            },
            |paint, x, y, range| paint.span(&mut vram[range], x, y),
        )
    }

    pub(super) fn textured_triangle(
        &self,
        vram: &mut [u16],
        vertices: [Vertex; 3],
        page: TexturePage,
        cache: &mut TextureCache,
        style: Style,
    ) -> u32 {
        // A completed indexed primitive selects its whole CLUT, even off-screen.
        // Packed texel lines, on the other hand, are fetched only on coverage.
        page.select_palette(vram, cache);
        let raw = style.op.0 & 1 != 0;
        let flat = core::array::from_fn(|i| ((vertices[0].color >> (8 * i)) & 255) as i32);
        let mut span = TextureSpan {
            page,
            cache,
            vram,
            writer: style.writer,
        };
        self.rasterize(
            vertices,
            |v, area| {
                (
                    Gradient::<2>::new(v, area, |p| u32::from(p.uv)),
                    (!raw && style.op.gouraud()).then(|| Gradient::<3>::new(v, area, |p| p.color)),
                )
            },
            |(uv, color), x, y, range| {
                let uvs = uv.samples(x, y);
                if raw {
                    span.draw(range, uvs, core::iter::repeat(()), |texel, (), _| texel);
                } else {
                    let row = style.dither_row(y);
                    let shade = |texel, rgb, col: usize| modulate(texel, rgb, row[col]);
                    if let Some(color) = color {
                        span.draw(range, uvs, color.samples(x, y), shade);
                    } else {
                        span.draw(range, uvs, core::iter::repeat(flat), shade);
                    }
                }
            },
        )
    }

    fn rasterize<A>(
        &self,
        mut vertices: [Vertex; 3],
        setup: impl FnOnce([Vertex; 3], i32) -> A,
        mut span: impl FnMut(&A, i32, i32, Range<usize>),
    ) -> u32 {
        vertices.sort_unstable_by_key(|v| (v.y, v.x));
        let [a, b, c] = vertices;
        let min_x = a.x.min(b.x).min(c.x);
        let max_x = a.x.max(b.x).max(c.x);
        let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        if area == 0 || max_x - min_x >= 1024 || c.y - a.y >= 512 {
            return 0;
        }

        let translate = |min: i32, offset| signed11((min + signed11(offset)) as u32) - min;
        let dx = translate(min_x, self.offset);
        let dy = translate(a.y, self.offset >> 11);
        let corner = |word: u32| ((word & 0x3ff) as i32, ((word >> 10) & 0x3ff) as i32);
        let (x0, y0) = corner(self.top_left);
        let (x1, y1) = corner(self.bottom_right);
        if x0 > x1
            || y0 > y1
            || min_x + dx > x1
            || max_x + dx <= x0
            || a.y + dy > y1
            || c.y + dy <= y0
        {
            return 0;
        }
        for v in &mut vertices {
            v.x += dx;
            v.y += dy;
        }
        let attributes = setup(vertices, area);
        let [a, b, c] = vertices;
        let mut work = 0;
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
                if left < right {
                    let base = (y as usize & Y_MASK) * VRAM_WIDTH;
                    span(
                        &attributes,
                        left,
                        y,
                        base + left as usize..base + right as usize,
                    );
                    work += (right - left) as u32;
                }
                long.advance();
                short.advance();
            }
        }
        work
    }
}
