//! The local memory that a draw reads and writes. The device takes the
//! draws of a pass and the pixels of a draw in any order, so none of them may
//! read what another one writes. Sets of pages settle that for almost every
//! draw. The exact checks run only when two sets meet.
use super::draw::{project, sprite_st, sprite_uv};
use super::{Raster, Surface, Vertex};
use core::ops::Range;

/// First and last column, first and last row.
pub(super) type Area = [(usize, usize); 2];

// GS pages wrap every four MiB. Include both ends of a wrapped surface.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pages(pub(super) [u64; 8]);

impl Pages {
    pub(super) const EMPTY: Self = Self([0; 8]);
    pub(super) const ALL: Self = Self([u64::MAX; 8]);

    pub(super) fn is_empty(self) -> bool {
        self.0 == [0; 8]
    }

    pub(super) fn count(self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
    }

    pub(super) fn intersects(self, other: Self) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }

    pub(super) fn insert(&mut self, other: Self) {
        for (dest, bits) in self.0.iter_mut().zip(other.0) {
            *dest |= bits;
        }
    }

    pub(super) fn remove(&mut self, other: Self) {
        for (dest, bits) in self.0.iter_mut().zip(other.0) {
            *dest &= !bits;
        }
    }

    /// One bit for each 16 pages, set if any of them is in the set.
    pub(super) fn groups(self) -> u32 {
        const LOW: u64 = 0x7fff_7fff_7fff_7fff;
        self.0.into_iter().rev().fold(0, |groups, word| {
            // The top bit of each part shows whether any other bit is set.
            // The product brings the four of them together.
            let any = (((word & LOW) + LOW) | word) >> 15 & 0x0001_0001_0001_0001;
            let four = any.wrapping_mul(0x0001_0002_0004_0008) >> 48;
            groups << 4 | four as u32 & 15
        })
    }

    pub(super) fn common(self, other: Self) -> Self {
        Self(core::array::from_fn(|i| self.0[i] & other.0[i]))
    }

    pub(super) fn iter(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().enumerate().flat_map(|(i, mut bits)| {
            core::iter::from_fn(move || {
                let page = (bits != 0).then(|| i * 64 + bits.trailing_zeros() as usize);
                bits &= bits.wrapping_sub(1);
                page
            })
        })
    }

    fn insert_run(&mut self, start: usize, count: usize) {
        let (mut page, mut left) = (start % 512, count.min(512));
        while left != 0 {
            let run = left.min(64 - page % 64);
            self.0[page / 64] |= u64::MAX >> (64 - run) << (page % 64);
            page = (page + run) % 512;
            left -= run;
        }
    }

    pub(super) fn rect(s: Surface, [(left, right), (top, bottom)]: Area) -> Self {
        let (w, h) = s.page();
        let pitch = s.pitch();
        // A surface that starts inside a page reaches into one more.
        let columns = right / w - left / w + 1 + usize::from(s.base & 31 != 0);
        let first = s.base / 32 + top / h * pitch + left / w;
        let mut pages = Self::EMPTY;
        // Rows of pages repeat after 512 at the latest.
        let rows = (bottom / h - top / h + 1).min(512);
        if columns >= pitch {
            // Touching or overlapping rows form one continuous interval,
            // even across page 511. insert_run wraps and caps it once.
            pages.insert_run(first, (rows - 1) * pitch + columns);
        } else {
            for row in 0..rows {
                pages.insert_run(first + row * pitch, columns);
            }
        }
        pages
    }
}

/// Texels that a lookup can address after CLAMP, given the first and last
/// coordinate on each axis before it, or for any coordinate without them.
pub(super) fn texels(tex: u64, clamp: u64, reach: Option<[(i32, i32); 2]>) -> Area {
    core::array::from_fn(|i| {
        let mode = (clamp >> (2 * i)) & 3;
        let size = 1i32 << ((tex >> (26 + 4 * i)) & 15);
        let low = ((clamp >> (4 + 20 * i)) & 1023) as i32;
        let high = ((clamp >> (14 + 20 * i)) & 1023) as i32;
        let whole = match mode {
            0 | 1 => (0, size - 1),
            2 => (0, high),
            _ => (0, low | high),
        };
        let (first, last) = match (mode, reach.map(|reach| reach[i])) {
            // Within one repetition.
            (0, Some((first, last))) if first & -size == last & -size => {
                (first & (size - 1), last & (size - 1))
            }
            (1, Some((first, last))) => (first.clamp(0, size - 1), last.clamp(0, size - 1)),
            (2, Some((first, last))) if low <= high => {
                (first.clamp(low, high), last.clamp(low, high))
            }
            _ => whole,
        };
        (first as usize, last as usize)
    })
}

/// The palette entries that an indexed texture can use.
pub(super) fn palette(tex: u64, clut: u64) -> Option<Patch> {
    let bits = Surface::texture(tex).bits();
    if bits > 8 {
        return None;
    }
    let window = tex >> 55 & 1 != 0;
    let start = (tex >> 56) as usize % 32 * 16;
    let last = start + (1 << bits) - 1;
    let area = if window {
        let left = (clut >> 6) as usize % 64 * 16;
        let row = (clut >> 12) as usize % 1024;
        [(left + start, left + last), (row, row)]
    } else if bits == 4 {
        // CSM1 exchanges bits 3 and 4 of an entry, so that 16 of them fill
        // two rows of eight.
        let (left, top) = (start / 16 % 2 * 8, start / 32 * 2);
        [(left, left + 7), (top, top + 1)]
    } else {
        [(0, 15), (start / 32 * 2, last / 32 * 2 + 1)]
    };
    Some(Patch {
        surface: Surface {
            base: (tex >> 37) as usize & 16383,
            width: if window { clut as usize & 63 } else { 1 },
            format: (tex >> 51) as u8 & 15,
        },
        area,
    })
}

/// A rectangle of a surface.
#[derive(Clone, Copy)]
pub(super) struct Patch {
    pub surface: Surface,
    pub area: Area,
}

impl Patch {
    fn pages(self) -> Pages {
        Pages::rect(self.surface, self.area)
    }

    /// The 256-byte blocks under the rectangle.
    fn blocks(self) -> impl Iterator<Item = usize> {
        let (w, h) = self.surface.block();
        let [(left, right), (top, bottom)] = self.area;
        (top / h..=bottom / h)
            .flat_map(move |y| (left / w..=right / w).map(move |x| (x * w, y * h)))
            .map(move |(x, y)| self.surface.address(x, y).0 / 64)
    }

    /// As `pages`, but exact when the surface starts inside a page.
    pub(super) fn block_pages(self) -> Pages {
        let mut pages = Pages::EMPTY;
        for block in self.blocks() {
            pages.0[block / 32 / 64] |= 1 << (block / 32 % 64);
        }
        pages
    }

    /// No word of memory holds a pixel of both.
    fn apart(self, other: Self) -> bool {
        if !self.pages().intersects(other.pages()) {
            return true;
        }
        let (a, b) = (self.surface, other.surface);
        let (w, h) = a.page();
        let pages = |i: usize, size: usize| {
            let first = self.area[i].0.min(other.area[i].0);
            let last = self.area[i].1.max(other.area[i].1);
            last / size - first / size
        };
        let (across, down) = (pages(0, w), pages(1, h));
        if a.same_words(b) && a.distinct(across, down) {
            // Only the same coordinates give the same word, except that a
            // word also holds the 16-bit pixel eight columns away.
            let unit = [if a.bits() == 16 { 16 } else { 1 }, 1];
            return (0..2).any(|i| {
                let [(first, last), (from, to)] =
                    [self.area[i], other.area[i]].map(|(x, y)| (x / unit[i], y / unit[i]));
                last < from || to < first
            });
        }
        // Without a common layout, blocks are the finest unit. An area that
        // exceeds local memory uses all of them.
        if (across + 1) * (down + 1) > 512 {
            return false;
        }
        let mut seen = [0u64; 256];
        for block in self.blocks() {
            seen[block / 64] |= 1 << (block % 64);
        }
        !other
            .blocks()
            .any(|block| seen[block / 64] >> (block % 64) & 1 != 0)
    }
}

/// What a draw, or a band of its rows, reads and writes.
#[derive(Clone, Copy)]
pub(super) struct Footprint {
    color: Patch,
    depth: Option<Patch>,
    texture: Option<Patch>,
    palette: Option<Patch>,
    z_write: bool,
}

/// The pages of a footprint.
#[derive(Clone, Copy)]
pub(super) struct DrawPages {
    pub color: Pages,
    pub depth: Pages,
    /// With the palette, but without `high`.
    pub texture: Pages,
    /// Sampled pages where the draw also writes Z24. The texture is in the
    /// high bits, which those writes keep. A frozen copy of these pages
    /// spares the lookup a race with them.
    pub high: Pages,
}

impl Footprint {
    fn texture_above_depth(&self) -> bool {
        self.z_write
            && self.depth.is_some_and(|z| z.surface.format == 0x31)
            && self
                .texture
                .is_some_and(|t| matches!(t.surface.format, 27 | 36 | 44))
    }

    pub(super) fn pages(&self) -> DrawPages {
        let color = self.color.pages();
        let depth = self.depth.map_or(Pages::EMPTY, Patch::pages);
        let mut texture = self.texture.map_or(Pages::EMPTY, Patch::pages);
        let mut high = Pages::EMPTY;
        if self.texture_above_depth() {
            for i in 0..8 {
                high.0[i] = texture.0[i] & depth.0[i];
                texture.0[i] &= !depth.0[i];
            }
        }
        if let Some(palette) = self.palette {
            texture.insert(palette.block_pages());
        }
        DrawPages {
            color,
            depth,
            texture,
            high,
        }
    }

    /// No pixel reads or writes a word that another one writes. A pixel may
    /// not even use one word for both its color and its depth.
    fn independent(&self) -> bool {
        let apart = |a: Option<Patch>, b: Option<Patch>| match (a, b) {
            (Some(a), Some(b)) => a.apart(b),
            _ => true,
        };
        let color = Some(self.color);
        let written = self.depth.filter(|_| self.z_write);
        apart(color, self.depth)
            && apart(color, self.texture)
            && apart(color, self.palette)
            && (self.texture_above_depth() || apart(written, self.texture))
            && apart(written, self.palette)
    }
}

impl DrawPages {
    /// The draw may read what it writes.
    pub(super) fn meet(&self, z_write: bool) -> bool {
        self.color.intersects(self.depth)
            || self.color.intersects(self.texture)
            || z_write && self.depth.intersects(self.texture)
    }
}

/// TEX0, CLAMP and TEXCLUT, with the kind of coordinates and the filter.
#[derive(Clone, Copy)]
pub(super) struct Lookup {
    pub tex: u64,
    pub clamp: u64,
    pub clut: u64,
    pub fixed: bool,
    pub linear: bool,
    /// Every S, T and Q that the draw uses is a number.
    pub finite: bool,
}

/// The state that decides which memory a draw uses.
pub(super) struct Draw<'a> {
    pub kind: u64,
    extrapolate: bool,
    pub vertices: &'a [Vertex],
    pub color: Surface,
    pub depth: Option<Surface>,
    pub z_write: bool,
    pub texture: Option<Lookup>,
}

impl Raster {
    /// The pixels in the scissor that a primitive can cover.
    pub(super) fn pixels(&self, kind: u64, vertices: &[Vertex]) -> Option<Area> {
        let scissor = self.regs[0x40 + (self.prim() >> 9 & 1) as usize];
        let span = |axis: fn(&Vertex) -> i32, clip: u64| {
            let (first, last) = (
                vertices.iter().map(axis).min()?,
                vertices.iter().map(axis).max()?,
            );
            // Points and lines draw the pixels that they touch, the others
            // those with a sample point from the first edge up to the last.
            let (start, end) = if kind <= 2 {
                (first >> 4, (last >> 4) + 1)
            } else {
                ((first + 15) >> 4, (last + 15) >> 4)
            };
            // AA1 can reach across a page or scissor boundary even
            // when the unexpanded primitive contains no sample.
            let fringe = i32::from(self.aa1(kind));
            let start = (start - fringe).max(clip as i32 & 2047);
            let end = (end + fringe).min(((clip >> 16) as i32 & 2047) + 1);
            (start < end).then(|| (start as usize, end as usize - 1))
        };
        Some([span(|v| v.x, scissor)?, span(|v| v.y, scissor >> 32)?])
    }

    /// The memory that a primitive uses in the current state.
    pub(super) fn draw<'a>(&self, kind: u64, vertices: &'a [Vertex]) -> Draw<'a> {
        let prim = self.prim();
        let ctx = (prim >> 9 & 1) as usize;
        let color = Surface::frame(self.regs[0x4c + ctx]);
        let (test, zbuf) = (self.regs[0x47 + ctx], self.regs[0x4e + ctx]);
        let z_write = test & 65536 != 0 && zbuf >> 32 & 1 == 0;
        // ALWAYS with a masked Z buffer cannot use the depth.
        let depth = z_write || test & 65536 != 0 && test >> 17 & 3 != 1;
        let number = |bits: &u32| f32::from_bits(*bits).is_finite();
        Draw {
            kind,
            extrapolate: kind >= 3 && self.aa1(kind),
            vertices,
            color,
            depth: depth.then(|| Surface {
                base: (zbuf as usize & 511) * 32,
                width: color.width,
                format: (zbuf >> 24 & 15) as u8 | 48,
            }),
            z_write,
            texture: (prim & 16 != 0).then(|| Lookup {
                tex: self.regs[6 + ctx],
                clamp: self.regs[8 + ctx],
                clut: self.regs[0x1c],
                fixed: prim & 256 != 0,
                linear: self.linear_filter(ctx),
                finite: prim & 256 != 0
                    || vertices.iter().enumerate().all(|(n, v)| {
                        // A sprite ignores the Q of its first vertex.
                        let used = if kind == 6 && n == 0 { 2 } else { 3 };
                        v.stq[..used].iter().all(number)
                    }),
            }),
        }
    }
}

/// Bands that one draw may take. Halving an image in place needs one more
/// each time its height doubles.
pub(super) const BANDS: usize = 16;

impl Draw<'_> {
    /// Each pixel up to a column and a row has a color and a depth address of
    /// its own. Neither the pitch nor the end of local memory brings two
    /// together.
    pub(super) fn distinct(&self, [right, bottom]: [usize; 2]) -> bool {
        [Some(self.color), self.depth].iter().flatten().all(|s| {
            let (w, h) = s.page();
            s.distinct(right / w, bottom / h)
        })
    }

    /// The footprint of the pixels in an area. `exact` spends more time on
    /// the texels of a triangle that extends past it.
    pub(super) fn footprint(&self, area: Area, exact: bool) -> Footprint {
        let pixels = |surface| Patch { surface, area };
        Footprint {
            color: pixels(self.color),
            depth: self.depth.map(pixels),
            texture: self.texture.map(|t| Patch {
                surface: Surface::texture(t.tex),
                area: texels(t.tex, t.clamp, self.reach(&t, area, exact)),
            }),
            palette: self.texture.and_then(|t| palette(t.tex, t.clut)),
            z_write: self.z_write,
        }
    }

    /// First and last texel coordinate on each axis before CLAMP, unless
    /// they have no useful limit.
    fn reach(&self, t: &Lookup, area: Area, exact: bool) -> Option<[(i32, i32); 2]> {
        // AA1 triangles continue beyond their vertices. Even Q can
        // change sign, so include every texel allowed by CLAMP. Keep
        // the full range when testing for dependencies between bands.
        if self.extrapolate || !t.finite {
            return None;
        }
        let fixed = if self.kind == 6 {
            self.sprite_reach(t, area)
        } else {
            self.triangle_reach(t, area, exact)
        }?;
        // A sample between two texels uses both.
        Some(fixed.map(|(first, last)| {
            if t.linear {
                let (first, last) = (first.saturating_sub(8), last.saturating_sub(8));
                (first >> 4, (last >> 4) + i32::from(last & 15 != 0))
            } else {
                (first >> 4, last >> 4)
            }
        }))
    }

    /// Coordinates of a sprite in sixteenths of a texel. Every step of the
    /// rasterizer's formula is monotonic, so the outer pixels have the limits.
    fn sprite_reach(&self, t: &Lookup, area: Area) -> Option<[(i32, i32); 2]> {
        let (a, b) = (self.vertices[0], self.vertices[1]);
        let mut fixed = [(0, 0); 2];
        for (i, (start, end)) in [(a.x, b.x), (a.y, b.y)].into_iter().enumerate() {
            let at = |pixel: usize| {
                let (offset, span) = (16 * pixel as i32 - start, end - start);
                if t.fixed {
                    return Some(i32::from(sprite_uv(a.uv[i], b.uv[i], offset, span)));
                }
                let coord = sprite_st(a.stq[i], b.stq[i], offset, span);
                let value = project(t.tex, i, coord, b.stq[2]);
                value.is_finite().then_some(value as i32)
            };
            let (first, last) = (at(area[i].0)?, at(area[i].1)?);
            fixed[i] = (first.min(last), first.max(last));
        }
        Some(fixed)
    }

    /// The least |Q| of the vertices, and whether they all have the same one.
    /// Q must keep its sign and most of its precision between them.
    fn least_q(&self) -> Option<(f64, bool)> {
        let q = |v: &Vertex| f64::from(f32::from_bits(v.stq[2]));
        let sign = q(&self.vertices[0]).signum();
        let (mut least, mut most) = (f64::INFINITY, 0f64);
        for v in self.vertices {
            let q = q(v) * sign;
            (least, most) = (least.min(q), most.max(q));
        }
        let usable = least > 1e-20 && most <= least * f64::from(1 << 24);
        usable.then_some((least, least == most))
    }

    /// As `sprite_reach` for points, lines and triangles. A coordinate is a
    /// ratio of two values that are linear in X and Y, so the corners of a
    /// shape have its limits.
    fn triangle_reach(&self, t: &Lookup, area: Area, exact: bool) -> Option<[(i32, i32); 2]> {
        let (least, flat) = if t.fixed {
            (1.0, true)
        } else {
            self.least_q()?
        };
        let corner = |v: &Vertex| -> [f64; 5] {
            let [s, t, q] = if t.fixed {
                [f64::from(v.uv[0]), f64::from(v.uv[1]), 1.0]
            } else {
                v.stq.map(|bits| f64::from(f32::from_bits(bits)))
            };
            [f64::from(v.x), f64::from(v.y), s, t, q]
        };
        let inside = match self.vertices {
            [a, b, c] if exact => Some(clip([a, b, c].map(corner), area)),
            _ => None,
        };
        let mut fixed = [(0, 0); 2];
        for (i, fixed) in fixed.iter_mut().enumerate() {
            let scale = if t.fixed {
                1.0
            } else {
                f64::from(16u32 << (t.tex >> (26 + 4 * i) & 15))
            };
            let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut largest = 0f64;
            let mut origin = 0.0;
            for (n, v) in self.vertices.iter().enumerate() {
                let value = if t.fixed {
                    f64::from(v.uv[i])
                } else {
                    largest = largest.max(f64::from(f32::from_bits(v.stq[i])).abs());
                    f64::from(project(t.tex, i, v.stq[i], v.stq[2]))
                };
                (low, high) = (low.min(value), high.max(value));
                if n == 0 {
                    origin = value;
                }
            }
            // S, Q and their quotient round to 24 bits each, and the steps
            // before that to 53. For UV this is less than a unit.
            let margin = if t.fixed {
                0.5
            } else {
                largest * scale / least / f64::from(1 << 21)
            };
            // Interpolation starts from the first vertex and adds a share of
            // the differences. It cannot pass that vertex when it is the
            // lowest or the highest.
            if !(flat && origin == low) {
                low -= margin;
            }
            if !(flat && origin == high) {
                high += margin;
            }
            if let Some((corners, count @ 1..)) = &inside {
                let (mut first, mut last) = (f64::INFINITY, f64::NEG_INFINITY);
                for corner in &corners[..*count] {
                    let value = corner[2 + i] * scale / corner[4];
                    (first, last) = (first.min(value), last.max(value));
                }
                low = low.max(first - margin);
                high = high.min(last + margin);
            }
            *fixed = (low as i32, high as i32);
        }
        Some(fixed)
    }

    /// Cut the rows of an area into bands that read nothing they write. The
    /// guest sees a sprite or a triangle drawn from top to bottom, so bands
    /// in consecutive passes have the same result. Return the last rows.
    pub(super) fn bands(&self, area: Area) -> Option<([usize; BANDS], usize)> {
        let [columns, (top, bottom)] = area;
        let free = |rows: Range<usize>| {
            let area = [columns, (rows.start, rows.end - 1)];
            self.footprint(area, true).independent()
        };
        let mut ends = [bottom; BANDS];
        if free(top..bottom + 1) {
            return Some((ends, 1));
        }
        if self.kind < 3 {
            return None;
        }
        let mut start = top;
        for n in 0..BANDS {
            if !free(start..start + 1) {
                return None;
            }
            // Double the band until it meets itself, then halve the step.
            let (mut end, mut limit) = (start + 1, bottom + 2);
            while end + 1 < limit {
                let next = if limit > bottom + 1 {
                    (2 * end - start).min(bottom + 1)
                } else {
                    end.midpoint(limit)
                };
                if free(start..next) {
                    end = next;
                } else {
                    limit = next;
                }
            }
            ends[n] = end - 1;
            if end > bottom {
                return Some((ends, n + 1));
            }
            start = end;
        }
        None
    }
}

/// Cut a triangle to the sample points of an area. Each corner has X, Y and
/// values that are linear in both. A convex shape gains one corner per side.
/// Rounding can bend it, but never past 13.
fn clip(triangle: [[f64; 5]; 3], area: Area) -> ([[f64; 5]; 13], usize) {
    let mut shape = [[0.0; 5]; 13];
    shape[..3].copy_from_slice(&triangle);
    let mut count = 3;
    for (axis, &(first, last)) in area.iter().enumerate() {
        // Keep samples on the edge, whatever the rounding.
        for (side, limit) in [(1.0, 16.0 * first as f64), (-1.0, 16.0 * last as f64)] {
            let limit = limit - side / 1024.0;
            let (from, corners) = (shape, count);
            count = 0;
            for i in 0..corners {
                let (a, b) = (from[i], from[(i + 1) % corners]);
                let (inside, next) = (side * (a[axis] - limit), side * (b[axis] - limit));
                if inside >= 0.0 {
                    shape[count] = a;
                    count += 1;
                }
                if inside * next < 0.0 {
                    let share = inside / (inside - next);
                    shape[count] = core::array::from_fn(|k| a[k] + share * (b[k] - a[k]));
                    shape[count][axis] = limit;
                    count += 1;
                }
            }
        }
    }
    (shape, count)
}

#[cfg(test)]
mod tests {
    use super::super::Reference;
    use super::super::draw::{edge, triangle_span};
    use super::super::tests::{RandomDraw, SoftGpu, random};
    use super::*;
    use std::collections::HashSet;

    /// Two rasterizers with the same random memory, and that memory.
    fn pair() -> ([Box<Raster>; 2], Vec<u8>) {
        let mut next = random(0x510e_527f_ade6_82d1);
        let memory: Vec<u8> = (0..1 << 19).flat_map(|_| next().to_le_bytes()).collect();
        let pair = [(); 2].map(|()| {
            let mut gs = Reference::new().unwrap().raster.take().unwrap();
            gs.vram.as_mut_slice().copy_from_slice(&memory);
            gs
        });
        (pair, memory)
    }

    /// Byte ranges of the words that hold the pixels of a patch.
    fn words(patch: Patch) -> impl Iterator<Item = Range<usize>> {
        let [(left, right), (top, bottom)] = patch.area;
        (top..=bottom)
            .flat_map(move |y| (left..=right).map(move |x| patch.surface.address(x, y).0))
            .map(|word| 4 * word..4 * word + 4)
    }

    #[test]
    fn every_page_is_in_the_group_of_its_sixteen() {
        for page in 0..512 {
            let mut pages = Pages::EMPTY;
            pages.insert_run(page, 1);
            assert_eq!(pages.groups(), 1 << (page / 16), "{page}");
            assert!(pages.iter().eq([page]) && pages.count() == 1);
        }
        assert_eq!((Pages::ALL.groups(), Pages::EMPTY.groups()), (u32::MAX, 0));
    }

    /// Two patches of one surface must be told apart by the word, others by
    /// the block. Coordinates repeat past the pitch and past the last page.
    #[test]
    fn patches_are_apart_when_they_share_no_word_or_block() {
        let mut next = random(0xa54f_f53a_5f1d_36f1);
        let (mut shared, mut finer) = (0, 0);
        for i in 0..20_000 {
            let mut pick = |n: usize| (next() >> 8) as usize % n;
            let mut surface = |formats| Surface {
                base: [pick(256), 16383 - pick(256)][pick(2)],
                width: [0, 1, 2, 3, 32, 63][pick(6)],
                format: [0, 1, 48, 49, 2, 10, 50, 58, 27, 36, 44, 19, 20][pick(formats)],
            };
            let (target, mut other) = (surface(8), surface(13));
            let related = pick(4) != 0;
            if related {
                (other.base, other.width) = (target.base, target.width);
            }
            // The same page, by its coordinates or by others.
            let ((w, h), pitch) = (target.page(), target.pitch());
            let turn = pick(3);
            let (across, down, up) =
                [(0, 0, 0), (pitch, 0, 1), (512 % pitch, 512 / pitch, 0)][turn];
            let near = [w * pick(4), h * (1 + pick(3))];
            let far = [near[0] + w * across, near[1] + h * down - h * up];
            let mut area = |start: [usize; 2]| {
                start.map(|start| {
                    let first = start + pick(40);
                    (first, first + pick(32))
                })
            };
            let a = Patch {
                surface: target,
                area: area(near),
            };
            let b = Patch {
                surface: other,
                area: area(far),
            };
            let share = |unit: usize| {
                let units = |patch| words(patch).map(move |at| at.start / unit);
                let used: HashSet<_> = units(a).collect();
                units(b).any(|at| used.contains(&at))
            };
            let (word, block) = (share(4), share(256));
            let apart = a.apart(b);
            assert!(!(apart && word), "pair {i}");
            // A pair that spans all of memory may stay together.
            assert!(apart || block || turn == 2, "pair {i}");
            let wide = target.width >= 32 && target.bits() != 16;
            if wide && target.same_words(other) && turn == 0 {
                assert!(apart != word, "pair {i}");
                finer += usize::from(apart && block);
            }
            shared += usize::from(word);
        }
        assert!(shared > 2000 && finer > 10, "{shared} {finer}");
    }

    #[test]
    fn nothing_outside_its_footprint_affects_a_draw_or_changes() {
        let mut next = random(0x9b05_688c_2b3e_6c1f);
        let ([mut clean, mut noisy], memory) = pair();
        let inverse: Vec<u8> = memory.iter().map(|v| !v).collect();
        noisy.vram.as_mut_slice().copy_from_slice(&inverse);
        let mut drawn = 0;
        for i in 0..2000 {
            let draw = RandomDraw::new(&mut next, None);
            draw.set(&mut clean);
            draw.set(&mut noisy);
            let Some(area) = clean.pixels(draw.kind, draw.vertices()) else {
                continue;
            };
            let used = clean.draw(draw.kind, draw.vertices());
            let used = used.footprint(area, i % 2 == 0);
            let written = [Some(used.color), used.depth.filter(|_| used.z_write)];
            let written = || written.into_iter().flatten().flat_map(words);
            let all = [Some(used.color), used.depth, used.texture, used.palette];
            for at in all.into_iter().flatten().flat_map(words) {
                noisy.vram.as_mut_slice()[at.clone()].copy_from_slice(&memory[at]);
            }
            clean.primitive(draw.kind, draw.corners);
            noisy.primitive(draw.kind, draw.corners);
            let mut changed = false;
            for at in written() {
                let result = &clean.vram.as_slice()[at.clone()];
                assert_eq!(*result, noisy.vram.as_slice()[at.clone()], "draw {i}");
                changed |= *result != memory[at];
            }
            drawn += usize::from(changed);
            for at in written() {
                clean.vram.as_mut_slice()[at.clone()].copy_from_slice(&memory[at]);
            }
            for at in all.into_iter().flatten().flat_map(words) {
                noisy.vram.as_mut_slice()[at.clone()].copy_from_slice(&inverse[at]);
            }
            assert!(clean.vram.as_slice() == memory, "draw {i}");
            assert!(noisy.vram.as_slice() == inverse, "draw {i}");
        }
        assert!(drawn > 400, "{drawn}");
    }

    /// Bilinear lookups at texel centers use one texel each. If rounding
    /// ends just below a center, texel -1 joins them and may repeat as the
    /// last one of the texture.
    #[test]
    fn interpolation_can_pass_any_vertex_but_the_first() {
        let lookup = Lookup {
            tex: 10 << 26 | 10 << 30,
            clamp: 0,
            clut: 0,
            fixed: true,
            linear: true,
            finite: true,
        };
        let corner = |x: i32, y: i32| Vertex {
            x: 16 * x,
            y: 16 * y,
            uv: [16 * x as u16 + 8, 16 * y as u16 + 8],
            ..Default::default()
        };
        let mut below = 0;
        for (w, h) in (1..80).flat_map(|w| (1..80).map(move |h| (w, h))) {
            for turn in 0..3 {
                let mut vertices = [corner(w, 0), corner(0, 0), corner(0, h)];
                vertices.rotate_left(turn);
                let [a, b, c] = vertices;
                let draw = Draw {
                    kind: 3,
                    extrapolate: false,
                    vertices: &vertices,
                    color: Surface::frame(0),
                    depth: None,
                    z_write: false,
                    texture: Some(lookup),
                };
                // The steps of `interpolate`, along the left edge.
                let area = edge(a, b, c.x, c.y) as f64;
                let us = vertices.map(|v| f64::from(v.uv[0]));
                let lowest = (0..h)
                    .map(|y| {
                        let wb = edge(c, a, 0, 16 * y) as f64 / area;
                        let wc = edge(a, b, 0, 16 * y) as f64 / area;
                        us[0] + wb * (us[1] - us[0]) + wc * (us[2] - us[0])
                    })
                    .fold(f64::INFINITY, f64::min);
                let whole = [(0, w as usize), (0, h as usize - 1)];
                let [(first, _), _] = draw.reach(&lookup, whole, false).unwrap();
                if us[0] == 8.0 {
                    assert_eq!((lowest, first), (8.0, 0));
                } else {
                    assert_eq!(first, -1);
                    below += usize::from(lowest < 8.0);
                }
            }
        }
        assert!(below > 20, "{below}");
    }

    /// Perspective rounds S, T and Q one by one, so a pixel can pass the
    /// coordinates of all vertices. A cut can end where a texel starts.
    #[test]
    fn every_pixel_samples_within_the_reach_of_its_draw() {
        let mut next = random(0x3c6e_f372_fe94_f82b);
        let mut gs = Reference::new().unwrap().raster.take().unwrap();
        gs.regs[0x1a] = 1;
        gs.regs[0x40] = 2047 << 16 | 2047 << 48;
        let lookup = Lookup {
            tex: 10 << 26 | 10 << 30,
            clamp: 0,
            clut: 0,
            fixed: false,
            linear: false,
            finite: true,
        };
        // Texels before and after those of all vertices. Texels that the
        // pixels of a cut triangle use, and that its limits allow.
        let (mut before, mut after, mut used, mut allowed) = (0, 0, 0, 0);
        for i in 0..20_000 {
            let mut pick = |n: u64| (next() >> 8) % n;
            let kind = if pick(8) == 0 { 1 } else { 3 };
            let flat = pick(3) == 0;
            // The least of these leaves about ten bits of precision.
            let unit = if pick(16) == 0 { 1e-42 } else { 1.0 };
            // A texel boundary or a value just below it, whole texels per
            // pixel, or anything.
            let steps = [(); 2].map(|()| (pick(3), pick(200) as f32 + 1.0, pick(3) as u32));
            let corners = [(); 3].map(|()| {
                let at = [(); 2].map(|()| pick(40) as i32);
                let q = if flat {
                    unit
                } else {
                    (0.5 + pick(1 << 20) as f32 / (1 << 18) as f32) * unit
                };
                let [s, t] = core::array::from_fn(|axis| {
                    let texel = match steps[axis] {
                        (0, texel, below) => f32::from_bits(texel.to_bits() - below),
                        (1, _, step) => at[axis] as f32 * (step + 1) as f32,
                        _ => pick(1 << 14) as f32 / 16.0,
                    };
                    texel / 1024.0 * q
                });
                Vertex {
                    x: 16 * at[0],
                    y: 16 * at[1],
                    stq: [s, t, q].map(f32::to_bits),
                    ..Default::default()
                }
            });
            gs.regs[0] = kind | 16;
            let vertices = &corners[..if kind == 1 { 2 } else { 3 }];
            let Some(area) = gs.pixels(kind, vertices) else {
                continue;
            };
            let area = area.map(|(first, last)| {
                let first = first + pick(2) as usize * pick((last - first + 1) as u64) as usize;
                (
                    first,
                    last - pick(2) as usize * pick((last - first + 1) as u64) as usize,
                )
            });
            let exact = pick(4) != 0;
            let [columns, rows] = area;
            let [a, b, c] = corners;
            // The steps of `primitive`.
            let mut pixels = Vec::new();
            if kind == 1 {
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let n = ((dx.abs().max(dy.abs()) + 15) / 16).max(1);
                for i in 0..n {
                    let (x, y) = ((a.x + dx * i / n) >> 4, (a.y + dy * i / n) >> 4);
                    if (columns.0..=columns.1).contains(&(x as usize))
                        && (rows.0..=rows.1).contains(&(y as usize))
                    {
                        pixels.push(gs.interpolate([a, b, b], i as f64 / n as f64, 0., 0));
                    }
                }
            } else {
                let size = edge(a, b, c.x, c.y);
                if size == 0 {
                    continue;
                }
                for y in rows.0 as i32..=rows.1 as i32 {
                    let columns = columns.0 as i32..columns.1 as i32 + 1;
                    for x in triangle_span(corners, size, columns, y) {
                        let wb = edge(c, a, x * 16, y * 16) as f64 / size as f64;
                        let wc = edge(a, b, x * 16, y * 16) as f64 / size as f64;
                        pixels.push(gs.interpolate(corners, wb, wc, 0));
                    }
                }
            }
            if pixels.is_empty() {
                continue;
            }
            let draw = gs.draw(kind, vertices);
            let Some(limits) = draw.reach(&lookup, area, exact) else {
                assert!(unit < 1.0, "draw {i}");
                continue;
            };
            for (axis, (first, last)) in limits.into_iter().enumerate() {
                let texels = |points: &[Vertex]| {
                    let texel =
                        |v: &Vertex| project(lookup.tex, axis, v.stq[axis], v.stq[2]) as i32 >> 4;
                    let texels = points.iter().map(texel);
                    (texels.clone().min().unwrap(), texels.max().unwrap())
                };
                let (low, high) = texels(&pixels);
                assert!(first <= low && high <= last, "draw {i}: {limits:?}");
                let (least, most) = texels(vertices);
                before += usize::from(low < least);
                after += usize::from(high > most);
                if kind == 3 && exact {
                    used += high - low + 1;
                    allowed += last - first + 1;
                }
            }
        }
        assert!(before.min(after) > 1000, "{before} {after}");
        assert!(allowed * 4 < used * 5, "{allowed} for {used}");
    }

    /// Draws of one pass keep their order only where they cover the same
    /// pixel of the same targets.
    #[test]
    fn draws_in_one_pass_share_no_memory() {
        let mut next = random(0x5be0_cd19_137e_2179);
        let backend = SoftGpu::new();
        let mut gs = Reference::new().unwrap();
        gs.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
        let mut targets: Option<[u64; 6]> = None;
        let mut pass: Vec<Footprint> = Vec::new();
        // The batch and the index of that pass.
        let mut current = (0, 0);
        let (mut pairs, mut split, mut above) = (0, 0, 0);
        let mut wide = 0;
        for i in 0..8000 {
            // Change both targets, or only ZBUF to one that may overlap.
            let mut given = targets.filter(|_| i % 10 != 0);
            if let Some(targets) = given.as_mut().filter(|_| i % 10 == 5) {
                targets[4] = (targets[4] + (next() >> 8) % 3) % 24;
                targets[5] = [0, 1, 2, 10][(next() >> 8) as usize % 4];
            }
            let draw = RandomDraw::new(&mut next, given);
            targets = Some(draw.targets);
            draw.send(&mut gs);
            let raster = gs.raster.as_ref().unwrap();
            let Some(area) = raster.pixels(draw.kind, draw.vertices()) else {
                continue;
            };
            let state = raster.draw(draw.kind, draw.vertices());
            if !state.distinct(area.map(|(_, last)| last))
                || state.texture.is_some_and(|t| !t.finite)
            {
                continue;
            }
            let Some((ends, bands)) = state.bands(area) else {
                continue;
            };
            let [columns, (mut top, _)] = area;
            let batch = &raster.batch;
            let batches = backend.lock().unwrap().batches.len();
            for (n, &end) in ends[..bands].iter().enumerate() {
                let next = state.footprint([columns, (top, end)], true);
                top = end + 1;
                // A full batch may have left with the first bands.
                let Some(record) = (batch.records().len() + n).checked_sub(bands) else {
                    continue;
                };
                // For two uses of one surface, whether any two pixels of
                // both have different addresses. One lane then keeps the
                // order of the draws.
                let together = |a: Option<Patch>, b: Option<Patch>| {
                    let surface = |p: Patch| (p.surface.base, p.surface.width, p.surface.format);
                    let (a, b) = (a?, b?);
                    (surface(a) == surface(b)).then(|| {
                        let last = |i: usize| a.area[i].1.max(b.area[i].1);
                        let (w, h) = a.surface.page();
                        a.surface.distinct(last(0) / w, last(1) / h)
                    })
                };
                let index = batch.passes().partition_point(|&start| start <= record);
                if (batches, index) != current {
                    split += usize::from(i % 10 != 0);
                    let wraps = |old: &Footprint| {
                        together(Some(old.color), Some(next.color)) == Some(false)
                    };
                    wide += usize::from(pass.iter().any(wraps));
                    current = (batches, index);
                    pass.clear();
                }
                let apart = |a: Option<Patch>, b: Option<Patch>| match (a, b) {
                    (Some(a), Some(b)) => a.apart(b),
                    _ => true,
                };
                let same = |a: Option<Patch>, b: Option<Patch>| {
                    together(a, b).unwrap_or_else(|| apart(a, b))
                };
                let written = |f: &Footprint| f.depth.filter(|_| f.z_write);
                for last in &pass {
                    let (old, new) = (Some(last.color), Some(next.color));
                    assert!(same(old, new), "color of draw {i}");
                    let read_only = !last.z_write && !next.z_write;
                    assert!(read_only || same(last.depth, next.depth), "depth of {i}");
                    let mixed = apart(old, next.depth) && apart(last.depth, new);
                    assert!(mixed, "color and depth of draw {i}");
                    // The pass copies pages with a texture above depth before
                    // it writes depth there.
                    let free = |f: &Footprint, color, depth| {
                        apart(color, f.texture)
                            && apart(color, f.palette)
                            && apart(depth, f.palette)
                            && (f.texture_above_depth() || apart(depth, f.texture))
                    };
                    let earlier = free(&next, old, written(last));
                    assert!(earlier, "draw {i} samples an earlier result");
                    let later = free(last, new, written(&next));
                    assert!(later, "draw {i} overwrites an earlier texture");
                    above += usize::from(last.texture_above_depth());
                    pairs += 1;
                }
                pass.push(next);
            }
        }
        let counts = [pairs, split, above, wide];
        let enough = pairs > 1000 && split > 2000 && above > 20 && wide > 2;
        assert!(enough, "{counts:?}");
    }

    #[test]
    fn a_cut_draw_has_one_result_for_any_order_of_its_pixels() {
        let mut next = random(0x1f83_d9ab_fb41_bd6b);
        let ([mut guest, mut device], _) = pair();
        // Draws that never meet their own memory, that take one band or
        // several although their pages meet, and that stay on the CPU.
        let mut counts = [0; 4];
        for i in 0..5000 {
            let draw = RandomDraw::new(&mut next, None);
            draw.set(&mut guest);
            draw.set(&mut device);
            let Some(area) = guest.pixels(draw.kind, draw.vertices()) else {
                continue;
            };
            let state = guest.draw(draw.kind, draw.vertices());
            if !state.distinct(area.map(|(_, last)| last))
                || state.texture.is_some_and(|t| !t.finite)
            {
                continue;
            }
            let meets = state.footprint(area, false).pages().meet(state.z_write);
            let Some((ends, bands)) = state.bands(area) else {
                assert!(meets, "draw {i}");
                counts[3] += 1;
                continue;
            };
            counts[if meets { bands.min(2) } else { 0 }] += 1;
            assert!(meets || bands == 1, "draw {i}");
            guest.primitive(draw.kind, draw.corners);
            let [(left, right), (mut top, bottom)] = area;
            for &end in &ends[..bands] {
                let mut pixels: Vec<_> = (top..=end)
                    .flat_map(|y| (left..=right).map(move |x| (x as u64, y as u64)))
                    .collect();
                for n in (1..pixels.len()).rev() {
                    pixels.swap(n, next() as usize % (n + 1));
                }
                for (x, y) in pixels {
                    device.regs[0x40 + draw.context] = x | x << 16 | y << 32 | y << 48;
                    device.primitive(draw.kind, draw.corners);
                }
                top = end + 1;
            }
            assert_eq!(top, bottom + 1, "draw {i}");
            assert!(
                guest.vram.as_slice() == device.vram.as_slice(),
                "draw {i} in {bands} bands"
            );
        }
        assert!(counts.iter().all(|&n| n > 60), "{counts:?}");
    }
}

#[test]
fn contiguous_page_rows_preserve_wrap_and_stride_gaps() {
    for format in [0, 2, 10, 19, 20, 27, 36, 44, 48, 49, 50, 58] {
        for base in [0, 1, 63 * 32, 511 * 32, 16383] {
            for width in [0, 1, 2, 3, 8, 16, 32, 63] {
                let surface = Surface {
                    base,
                    width,
                    format,
                };
                let (w, h) = surface.page();
                let pitch = surface.pitch();
                for cols in [1, pitch.saturating_sub(1).max(1), pitch, pitch + 1, 32] {
                    for rows in [1, 2, 32, 64] {
                        let area = [(w + 1, w * (1 + cols) - 1), (h + 1, h * (1 + rows) - 1)];
                        let mut expected = Pages::EMPTY;
                        for row in 1..=rows {
                            let start = base / 32 + row * pitch + 1;
                            expected.insert_run(start, cols + usize::from(base % 32 != 0));
                        }
                        assert!(Pages::rect(surface, area) == expected);
                    }
                }
            }
        }
    }
}
