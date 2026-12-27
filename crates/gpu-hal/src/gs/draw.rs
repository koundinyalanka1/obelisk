mod antialias;

use super::footprint::Pages;
use super::{Raster, Surface, Vertex, channel, channels, expand};

pub(super) fn edge(a: Vertex, b: Vertex, x: i32, y: i32) -> i64 {
    (b.x - a.x) as i64 * (y - a.y) as i64 - (b.y - a.y) as i64 * (x - a.x) as i64
}
// Intersect a horizontal span with all three half planes using the
// top-left rule. The unbiased edge values still drive interpolation.
pub(super) fn triangle_span(
    [a, b, c]: [Vertex; 3],
    area: i64,
    xs: std::ops::Range<i32>,
    y: i32,
) -> std::ops::Range<i32> {
    clipped_span::<false>([a, b, c], area, xs, y)
}

fn clipped_span<const AA: bool>(
    [a, b, c]: [Vertex; 3],
    area: i64,
    xs: std::ops::Range<i32>,
    y: i32,
) -> std::ops::Range<i32> {
    let mut lo = i64::from(xs.start);
    let mut hi = i64::from(xs.end);
    for (u, v) in [(b, c), (c, a), (a, b)] {
        let (u, v) = if area < 0 { (v, u) } else { (u, v) };
        let bias = if AA {
            // The outer edge has zero coverage. Clip even narrow, steep
            // triangles to the widened span before interpolating.
            1 - i64::from((v.y - u.y).abs().max((v.x - u.x).abs())) * 16
        } else {
            i64::from(v.y > u.y || v.y == u.y && v.x < u.x)
        };
        let intercept = edge(u, v, 0, y * 16) - bias;
        let slope = i64::from(u.y - v.y) * 16;
        // intercept + slope * x >= 0. Keep the quotient wide until
        // clipping, as a nearly horizontal edge can cross far off screen.
        if slope > 0 {
            lo = lo.max(-intercept.div_euclid(slope));
        } else if slope < 0 {
            hi = hi.min(intercept.div_euclid(-slope) + 1);
        } else if intercept < 0 {
            return 0..0;
        }
        if lo >= hi {
            return 0..0;
        }
    }
    lo as i32..hi as i32
}

#[inline]
fn depth_at([a, b, c]: [Vertex; 3], wb: f64, wc: f64) -> u32 {
    let base = f64::from(a.z);
    (base + wb * (f64::from(b.z) - base) + wc * (f64::from(c.z) - base)) as u32
}

fn alpha_pass(test: u64, src: u32) -> bool {
    let a = src >> 24;
    let r = (test >> 4) as u8 as u32;
    test & 1 == 0
        || match test >> 1 & 7 {
            0 => false,
            1 => true,
            2 => a < r,
            3 => a <= r,
            4 => a == r,
            5 => a >= r,
            6 => a > r,
            _ => a != r,
        }
}

// Each channel occupies its own 16-bit lane. The four weights sum to
// 256, so no product or sum can carry into the neighboring channel.
#[inline]
fn bilinear([a, b, c, d]: [u32; 4], u: u32, v: u32) -> u32 {
    let wide = |x: u32| (x & 0xff00ff) as u64 | (((x >> 8) & 0xff00ff) as u64) << 32;
    let row = |a, b| wide(a) * (16 - u) as u64 + wide(b) * u as u64;
    let sum = row(a, b) * (16 - v) as u64 + row(c, d) * v as u64;
    (sum >> 8) as u32 & 0xff00ff | (sum >> 32) as u32 & 0xff00ff00
}

// Fetch only contributing texels. A sprite can have a half-pixel
// displacement along just one axis, and clamping can collapse neighbors.
// Keep the four addresses explicit so the format-specific reads inline.
#[inline(always)]
fn filtered(horizontal: Axis, vertical: Axis, read: impl Fn(usize, usize) -> u32) -> u32 {
    let x = usize::from(horizontal.first);
    let y = usize::from(vertical.first);
    let right = usize::from(horizontal.next);
    let bottom = usize::from(vertical.next);
    let u = u32::from(horizontal.weight);
    let v = u32::from(vertical.weight);
    let a = read(x, y);
    if u == 0 || x == right {
        if v == 0 || y == bottom {
            return a;
        }
        return bilinear([a, 0, read(x, bottom), 0], 0, v);
    }
    let b = read(right, y);
    if v == 0 || y == bottom {
        return bilinear([a, b, 0, 0], u, 0);
    }
    bilinear([a, b, read(x, bottom), read(right, bottom)], u, v)
}

#[inline]
fn blend(src: u32, dst: u32, alpha: u64, clamp: bool) -> u32 {
    let a = match alpha >> 4 & 3 {
        0 => src >> 24,
        1 => dst >> 24,
        _ => (alpha >> 32) as u8 as u32,
    };
    let with_alpha = |rgb| (src & 0xff000000) | (rgb & 0xffffff);
    // Ignore the factor selector once we have its value.
    let mode = alpha & 0xcf;
    if mode == 0x44 && a <= 128 {
        // (Cs - Cd) * A / 128 + Cd becomes a nonnegative weighted
        // sum. Truncation agrees with the original arithmetic shift.
        if a == 128 {
            return src;
        }
        let b = 128 - a;
        let mix = |mask| (((src & mask) * a + (dst & mask) * b) >> 7) & mask;
        return with_alpha(mix(0xff00ff) | mix(0xff00));
    }
    if a == 0 || mode == 0x4a {
        // The product vanishes. Keep the source alpha even for Cd.
        return with_alpha(match alpha >> 6 & 3 {
            0 => src,
            1 => dst,
            _ => 0,
        });
    }
    if matches!(mode, 0x48 | 0x88 | 0x89) {
        // Cs * A / 128 + Cd, Cs * A / 128, or Cd * A / 128.
        let color = if mode == 0x89 { dst } else { src };
        if mode != 0x48 && a == 128 {
            return with_alpha(color);
        }
        // Each 16-bit lane holds up to 255 * 255. Drop fractional
        // bits before adding the destination so the sum fits too.
        let wide = |v: u32| u64::from(v & 0xff00ff) | u64::from(v & 0xff00) << 24;
        let mut rgb = ((wide(color) * u64::from(a)) >> 7) & 0x01ff_01ff_01ff;
        if mode == 0x48 {
            rgb += wide(dst);
        }
        if clamp {
            // The maximum is 508 + 255, so bits 8 and 9 detect all
            // overflows. Set just the affected low bytes to 255.
            let overflow = (rgb >> 8 | rgb >> 9) & 0x0001_0001_0001;
            rgb |= overflow * 255;
        }
        return with_alpha((rgb as u32 & 0xff00ff) | ((rgb >> 24) as u32 & 0xff00));
    }
    blend_general(src, dst, alpha, clamp)
}

fn blend_general(src: u32, dst: u32, alpha: u64, clamp: bool) -> u32 {
    let factor = match alpha >> 4 & 3 {
        0 => src >> 24,
        1 => dst >> 24,
        _ => (alpha >> 32) as u8 as u32,
    };
    channels(|l| {
        if l == 3 {
            return src >> 24;
        }
        let get = |n: u32| match alpha >> n & 3 {
            0 => channel(src, l) as i32,
            1 => channel(dst, l) as i32,
            _ => 0,
        };
        let v = (((get(0) - get(2)) * factor as i32) >> 7) + get(6);
        if clamp {
            v.clamp(0, 255) as u32
        } else {
            v as u32
        }
    })
}

#[derive(Default, Clone, Copy)]
struct Axis {
    first: u16,
    next: u16,
    weight: u8,
}

#[inline]
pub(super) fn pack16(v: u32) -> u32 {
    (v >> 3) & 31 | (v >> 6) & 992 | (v >> 9) & 31744 | (v >> 16) & 32768
}

// Interpolating the ratio first can round a source row just below a
// texel boundary (e.g. 61/448 * 448). Divide the combined numerator once.
pub(super) fn sprite_uv(a: u16, b: u16, offset: i32, span: i32) -> u16 {
    let start = i64::from(a);
    let delta = i64::from(b) - start;
    ((start * i64::from(span) + delta * i64::from(offset)) / i64::from(span)) as u16
}

#[inline]
pub(super) fn sprite_st(a: u32, b: u32, offset: i32, span: i32) -> u32 {
    let t = f64::from(offset) / f64::from(span);
    let start = f32::from_bits(a);
    (start + (f32::from_bits(b) - start) * t as f32).to_bits()
}

/// S / Q or T / Q in sixteenths of a texel. The sampler drops the fraction.
#[inline]
pub(super) fn project(tex: u64, i: usize, coord: u32, q: u32) -> f32 {
    let size = 1i32 << ((tex >> (26 + 4 * i)) & 15);
    f32::from_bits(coord) * (size * 16) as f32 / f32::from_bits(q)
}

impl Axis {
    #[inline]
    fn new(tex: u64, clamp: u64, linear: bool, i: usize, fixed: i32) -> Self {
        let size = 1 << ((tex >> (26 + 4 * i)) & 15);
        let value = fixed.saturating_sub(if linear { 8 } else { 0 });
        let coord = |offset| {
            let u: i32 = (value >> 4) + offset;
            let lo = (clamp >> (4 + i * 20)) as i32 & 1023;
            let hi = (clamp >> (14 + i * 20)) as i32 & 1023;
            (match (clamp >> (i * 2)) & 3 {
                0 => u & (size - 1),
                1 => u.clamp(0, size - 1),
                2 => u.max(lo).min(hi),
                _ => (u & lo) | hi,
            }) as u16
        };
        Self {
            first: coord(0),
            next: coord(1),
            weight: if linear { value as u8 & 15 } else { 0 },
        }
    }
}

impl Raster {
    // A block is 256 contiguous bytes for both color and depth. With an
    // invariant source and mask, the intra-block write order is immaterial.
    fn masked_blocks(
        &mut self,
        fb: Surface,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
        color: u32,
        mask: u32,
    ) {
        let (width, color, mask) = match fb.bits() {
            16 => (16, (color & 65535) * 65537, (mask & 65535) * 65537),
            24 => (8, color, mask | 0xff000000),
            _ => (8, color, mask),
        };
        debug_assert_eq!((xs.start | xs.end) & (width - 1), 0);
        debug_assert_eq!((ys.start | ys.end) & 7, 0);
        let color = color & !mask;
        for y in ys.step_by(8) {
            for x in xs.clone().step_by(width as usize) {
                let (word, _, _) = fb.address(x as usize, y as usize);
                debug_assert_eq!(word & 63, 0);
                self.dirty.mark(word);
                let block = &mut self.vram.as_mut_slice()[word * 4..][..256];
                let words = block.as_chunks_mut::<4>().0;
                if mask == 0 {
                    words.fill(color.to_le_bytes());
                } else {
                    for dst in words {
                        *dst = (u32::from_le_bytes(*dst) & mask | color).to_le_bytes();
                    }
                }
            }
        }
    }

    pub(super) fn vertex(&mut self, v: Vertex, kick: bool) {
        let kind = self.prim() & 7;
        let want = match kind {
            0 => 1,
            1 | 2 | 6 => 2,
            _ => 3,
        };
        self.vertices[self.count] = v;
        self.count += 1;
        if self.count < want {
            return;
        }
        let [a, b, c] = self.vertices;
        match kind {
            2 => {
                self.vertices[0] = b;
                self.count = 1
            }
            4 => {
                self.vertices[0] = b;
                self.vertices[1] = c;
                self.count = 2
            }
            5 => {
                self.vertices[1] = c;
                self.count = 2
            }
            _ => self.count = 0,
        }
        let ctx = ((self.prim() >> 9) & 1) as usize;
        let mut vertices = [a, b, c];
        if kick
            // A triangle's AA fringe can extrapolate Q past its vertices.
            && !(self.aa1(kind) && kind >= 3)
            && self.prim() & 16 != 0
            && self.uses_lod(ctx)
            && let Some(filter) = self.uniform_lod(ctx, kind, &mut vertices[..want])
        {
            // Neither the strip/fan vertices nor guest register state
            // change when a draw is lowered to a single texture level.
            let [tex, clamp, lod] = [6, 8, 0x14].map(|id| id + ctx);
            let saved = (self.regs[tex], self.regs[clamp], self.regs[lod]);
            (self.regs[tex], self.regs[clamp]) = self.level(ctx, filter.level);
            self.regs[lod] = 1 | 1 << 43 | u64::from(filter.linear) << 5;
            self.submit_draw(kind, want, vertices, kick);
            (self.regs[tex], self.regs[clamp], self.regs[lod]) = saved;
        } else {
            self.submit_draw(kind, want, vertices, kick);
        }
    }

    fn submit_draw(&mut self, kind: u64, want: usize, [a, b, c]: [Vertex; 3], kick: bool) {
        #[cfg(feature = "ps2-metrics")]
        if kick {
            self.activity.draws += 1;
        }
        if kick && self.aa1(kind) {
            emu_common::probe::gap("GS-AA1-approximate", kind as u32);
        }
        if kick && self.defer(kind, [a, b, c]) {
            return;
        }
        if kick {
            if self.backend.is_some() {
                let (read, write) = self.primitive_pages(kind, &[a, b, c][..want]);
                self.sync_for_cpu(read, write);
            } else {
                self.checkpoint();
            }
        }
        #[cfg(feature = "ps2-debug")]
        let report = self
            .watch
            .and_then(|pos| self.trace_pixel(pos, kind, [a, b, c], kick));
        if kick {
            self.primitive(kind, [a, b, c]);
        }
        #[cfg(feature = "ps2-debug")]
        if let Some(report) = report {
            report(self);
        }
    }

    #[cfg(feature = "ps2-debug")]
    #[cold]
    fn trace_pixel(
        &self,
        (x, y): (i32, i32),
        kind: u64,
        [a, b, c]: [Vertex; 3],
        kick: bool,
    ) -> Option<impl FnOnce(&Self) + use<>> {
        if !matches!(kind, 3..=6) {
            return None;
        }
        let last = if kind == 6 { b } else { c };
        let prim = self.prim();
        let ctx = (prim >> 9 & 1) as usize;
        let sc = self.regs[0x40 + ctx];
        let inside = |p: i32, l: i32, m: i32, r: i32, clip: u64| {
            (clip as i32 & 2047..=(clip >> 16) as i32 & 2047).contains(&p)
                && (l.min(m).min(r)..l.max(m).max(r)).contains(&(p * 16))
        };
        if !inside(x, a.x, b.x, last.x, sc) || !inside(y, a.y, b.y, last.y, sc >> 32) {
            return None;
        }
        if kind != 6 {
            let area = edge(a, b, c.x, c.y);
            if area == 0 || !triangle_span([a, b, c], area, x..x + 1, y).contains(&x) {
                return None;
            }
        }
        let frame = self.regs[0x4c + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let fb = Surface::frame(frame);
        let zb = Surface {
            base: (zbuf as usize & 511) * 32,
            width: fb.width,
            format: 0x30 | ((zbuf >> 24) as u8 & 15),
        };
        let values = move |r: &Self| [fb, zb].map(|s| r.raw_read(s, x as usize, y as usize));
        let before = values(self);
        Some(move |r: &Self| {
            eprintln!(
                "GS pixel {x},{y} kick={kick} prim={prim:x} frame={frame:x} zbuf={zbuf:x} tex={:x} test={:x} alpha={:x} xyz={:?} rgba={:x} before={before:08x?} after={:08x?}",
                r.regs[6 + ctx],
                r.regs[0x47 + ctx],
                r.regs[0x42 + ctx],
                [a, b, last].map(|p| (p.x, p.y, p.z)),
                last.rgba,
                values(r)
            );
        })
    }

    // Count fragments only for compute diagnostics. A command count
    // weights a full-screen clear and a clipped point equally.
    #[cfg(feature = "ps2-metrics")]
    pub(super) fn coverage(&self, kind: u64, [a, b, c]: [Vertex; 3]) -> u64 {
        let sc = self.regs[0x40 + (self.prim() as usize >> 9 & 1)];
        let clip = |r: u64| (r as i32 & 2047)..((r >> 16) as i32 & 2047) + 1;
        let (xs, ys) = (clip(sc), clip(sc >> 32));
        let enabled = |y: i32| self.regs[0x22] & 3 != 2 + (y & 1) as u64;
        if kind == 0 {
            return u64::from(
                xs.contains(&(a.x >> 4)) && ys.contains(&(a.y >> 4)) && enabled(a.y >> 4),
            );
        }
        if kind == 1 || kind == 2 {
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let n = ((dx.abs().max(dy.abs()) + 15) / 16).max(1);
            return (0..n)
                .filter(|&i| {
                    let y = (a.y + dy * i / n) >> 4;
                    xs.contains(&((a.x + dx * i / n) >> 4)) && ys.contains(&y) && enabled(y)
                })
                .count() as u64;
        }
        if kind > 6 {
            return 0;
        }
        let c = if kind == 6 { b } else { c };
        let bounds = |x: i32, y: i32, z: i32, r: std::ops::Range<i32>| {
            ((x.min(y).min(z) + 15) >> 4).max(r.start)..((x.max(y).max(z) + 15) >> 4).min(r.end)
        };
        let xs = bounds(a.x, b.x, c.x, xs);
        let ys = bounds(a.y, b.y, c.y, ys);
        let area = edge(a, b, c.x, c.y);
        if kind == 6 {
            return (xs.len() * ys.filter(|&y| enabled(y)).count()) as u64;
        }
        if area == 0 {
            return 0;
        }
        ys.filter(|&y| enabled(y))
            .map(|y| triangle_span([a, b, c], area, xs.clone(), y).len() as u64)
            .sum()
    }

    /// Pages that a primitive reads, and pages that it writes.
    fn primitive_pages(&self, kind: u64, vertices: &[Vertex]) -> (Pages, Pages) {
        let area = self.pixels(kind, vertices).filter(|_| kind <= 6);
        let Some(area) = area else {
            return (Pages::EMPTY, Pages::EMPTY);
        };
        let draw = self.draw(kind, vertices);
        let pages = draw.footprint(area, false).pages();
        let (mut read, mut write) = (pages.texture, pages.color);
        read.insert(pages.high);
        let ctx = (self.prim() >> 9 & 1) as usize;
        if draw.texture.is_some() && (self.uses_lod(ctx) || self.aa1(kind)) {
            read.insert(self.lod_pages(ctx));
        }
        if draw.z_write {
            write.insert(pages.depth);
        } else {
            read.insert(pages.depth);
        }
        (read, write)
    }

    pub(super) fn primitive(&mut self, kind: u64, [a, b, c]: [Vertex; 3]) {
        if self.aa1(kind) {
            if kind <= 2 {
                self.aa_line(a, b);
            } else {
                self.aa_triangle([a, b, c]);
            }
            return;
        }
        match kind {
            0 => self.pixel(a.x >> 4, a.y >> 4, a),
            1 | 2 => {
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let n = ((dx.abs().max(dy.abs()) + 15) / 16).max(1);
                for i in 0..n {
                    let wb = i as f64 / n as f64;
                    let p = self.interpolate([a, b, b], wb, 0., depth_at([a, b, b], wb, 0.));
                    self.pixel((a.x + dx * i / n) >> 4, (a.y + dy * i / n) >> 4, p)
                }
            }
            3..=6 => {
                let last = if kind == 6 { b } else { c };
                let area = edge(a, b, c.x, c.y);
                if kind != 6 && area == 0 {
                    return;
                }
                let prim = self.prim();
                let ctx = (prim as usize >> 9) & 1;
                let sc = self.regs[0x40 + ctx];
                let range = |x: i32, y: i32, z: i32, clip: u64| {
                    let start = ((x.min(y).min(z) + 15) >> 4).max(clip as i32 & 2047);
                    let end = ((x.max(y).max(z) + 15) >> 4).min(((clip >> 16) as i32 & 2047) + 1);
                    start..end
                };
                let xs = range(a.x, b.x, last.x, sc);
                let ys = range(a.y, b.y, last.y, sc >> 32);
                #[cfg(feature = "ps2-debug")]
                if xs.len() * ys.len() >= 8192 && {
                    static DRAWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    *DRAWS.get_or_init(|| std::env::var_os("OBELISK_PS2_DRAWS").is_some())
                } {
                    eprintln!(
                        "GS draw prim={prim:x} rect={xs:?},{ys:?} rgba={:x} uv={:?},{:?} stq={:x?},{:x?} frame={:x} tex={:x} filter={:x} clamp={:x} test={:x} zbuf={:x} alpha={:x}",
                        last.rgba,
                        a.uv,
                        last.uv,
                        a.stq,
                        last.stq,
                        self.regs[0x4c + ctx],
                        self.regs[6 + ctx],
                        self.regs[0x14 + ctx],
                        self.regs[8 + ctx],
                        self.regs[0x47 + ctx],
                        self.regs[0x4e + ctx],
                        self.regs[0x42 + ctx]
                    );
                }
                if kind == 6
                    && prim & 16 != 0
                    && let Some(copy) = self.sprite_copy(a, b)
                {
                    self.copy_sprite(Surface::frame(self.regs[0x4c + ctx]), a, b, xs, ys, copy);
                    return;
                }
                if kind == 6
                    && prim & (16 | 32 | 256) == (16 | 256)
                    && ys.len() >= 4
                    && xs.len() * ys.len() >= 512
                    && self.textured_sprite(a, b, xs.clone(), ys.clone())
                {
                    return;
                }
                if kind == 6
                    && prim & (16 | 32) == 0
                    && (self.clear_blocks(b, xs.clone(), ys.clone())
                        || self.fill_sprite(b, xs.clone(), ys.clone()))
                {
                    return;
                }
                if kind != 6 {
                    let test = self.regs[0x47 + ctx];
                    let zbuf = self.regs[0x4e + ctx];
                    // ALWAYS with a masked Z buffer cannot use the depth.
                    let needs_depth =
                        test & 65536 != 0 && (test >> 17 & 3 != 1 || zbuf >> 32 & 1 == 0);
                    let vertices = [a, b, c];
                    for y in ys {
                        // The span is already scissored. Apply SCANMSK once per row.
                        if self.regs[0x22] & 3 == 2 + (y & 1) as u64 {
                            continue;
                        }
                        for x in triangle_span(vertices, area, xs.clone(), y) {
                            let wb = edge(c, a, x * 16, y * 16) as f64 / area as f64;
                            let wc = edge(a, b, x * 16, y * 16) as f64 / area as f64;
                            let (x, y) = (x as usize, y as usize);
                            let z = if needs_depth {
                                depth_at(vertices, wb, wc)
                            } else {
                                c.z
                            };
                            self.fragment(x, y, z, |r| r.interpolate(vertices, wb, wc, z));
                        }
                    }
                    return;
                }
                for y in ys {
                    for x in xs.clone() {
                        let mut p = b;
                        if prim & 16 == 0 {
                            self.pixel(x, y, p);
                            continue;
                        }
                        for (i, dx, len) in
                            [(0, x * 16 - a.x, b.x - a.x), (1, y * 16 - a.y, b.y - a.y)]
                        {
                            if prim & 256 != 0 {
                                p.uv[i] = sprite_uv(a.uv[i], b.uv[i], dx, len);
                            } else {
                                p.stq[i] = sprite_st(a.stq[i], b.stq[i], dx, len);
                            }
                        }
                        self.pixel(x, y, p)
                    }
                }
            }
            _ => (),
        }
    }
    // Resolve constant color, alpha and depth decisions once per clear.
    // Write in pixel order because the two surfaces can alias, including
    // a 24-bit depth target sharing a word with a high-byte texture.
    fn clear_blocks(
        &mut self,
        b: Vertex,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
    ) -> bool {
        if (xs.start | xs.end | ys.start | ys.end) & 7 != 0 || self.regs[0x22] & 2 != 0 {
            return false;
        }
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let test = self.regs[0x47 + ctx];
        if test & 0x4000 != 0 || test & 65536 != 0 && test >> 17 & 3 != 1 {
            return false;
        }
        let frame = self.regs[0x4c + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let fb = Surface::frame(frame);
        let zb = Surface {
            base: (zbuf as usize & 511) * 32,
            width: fb.width,
            format: 0x30 | ((zbuf >> 24) as u8 & 15),
        };
        let mut write_z = test & 65536 != 0 && zbuf >> 32 & 1 == 0;
        let mut mask = (frame >> 32) as u32;
        if !alpha_pass(test, b.rgba) {
            match test >> 12 & 3 {
                0 => return true,
                1 => write_z = false,
                2 => mask = u32::MAX,
                _ => {
                    mask |= 0xff000000;
                    write_z = false;
                }
            }
        }
        let write_color = mask != u32::MAX;
        let aligned = |s: Surface| s.bits() != 16 || (xs.start | xs.end) & 15 == 0;
        if write_color && (!matches!(fb.format, 0 | 1 | 2 | 10) || !aligned(fb))
            || write_z && (!matches!(zb.format, 48 | 49 | 50 | 58) || !aligned(zb))
        {
            return false;
        }
        if write_color && write_z {
            // Reorder color and depth writes only on separate page ranges.
            let end = |s: Surface| {
                let height = if s.bits() == 16 { 64 } else { 32 };
                s.base / 32 + (ys.end as usize).div_ceil(height) * s.width
            };
            if xs.end as usize > fb.width * 64
                || end(fb).max(end(zb)) > 512
                || end(fb) > zb.base / 32 && end(zb) > fb.base / 32
            {
                return false;
            }
        }
        if write_color {
            if fb.bits() == 16 && self.regs[0x45] & 1 != 0 {
                return false;
            }
            let mut color = b.rgba;
            if prim & 64 != 0 && (self.regs[0x49] & 1 == 0 || color >> 31 != 0) {
                let alpha = self.regs[0x42 + ctx];
                let factor = match alpha >> 4 & 3 {
                    0 => color >> 24,
                    1 => 256, // destination alpha is unknown
                    _ => (alpha >> 32) as u8 as u32,
                };
                // Reduce (A-B)*C/128+D only for an exact zero or identity.
                let selected = if alpha & 3 == alpha >> 2 & 3 || factor == 0 {
                    alpha >> 6 & 3
                } else if factor == 128 && alpha >> 2 & 3 == alpha >> 6 & 3 {
                    alpha & 3
                } else {
                    return false;
                };
                match selected {
                    0 => (),
                    1 => mask |= 0xffffff,
                    _ => color &= 0xff000000,
                }
            }
            color |= (self.regs[0x4a + ctx] as u32 & 1) << 31;
            if fb.bits() == 16 {
                color = pack16(color);
                mask = pack16(mask);
            }
            self.masked_blocks(fb, xs.clone(), ys.clone(), color, mask);
        }
        if write_z {
            self.masked_blocks(zb, xs, ys, b.z, 0);
        }
        true
    }

    fn fill_sprite(
        &mut self,
        b: Vertex,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
    ) -> bool {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let frame = self.regs[0x4c + ctx];
        let fb = Surface::frame(frame);
        let test = self.regs[0x47 + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let alpha = self.regs[0x42 + ctx];
        if fb.format > 1
            || self.regs[0x22] & 2 != 0
            || test & 0x4001 != 0
            || test & 65536 != 0 && test >> 17 & 3 != 1
        {
            return false;
        }
        // A=B and D=Cs gives Cs for every factor, even when PABE is set.
        let blend_identity = alpha & 3 == (alpha >> 2) & 3 && alpha & 0xc0 == 0;
        let masked = frame >> 32 == u64::from(u32::MAX);
        if !masked && (frame >> 32 != 0 || prim & 64 != 0 && !blend_identity) {
            return false;
        }
        let write_z = test & 65536 != 0 && zbuf >> 32 & 1 == 0;
        let color = b.rgba | ((self.regs[0x4a + ctx] as u32 & 1) << 31);
        let zb = Surface {
            base: (zbuf as usize & 511) * 32,
            width: fb.width,
            format: 0x30 | ((zbuf >> 24) as u8 & 15),
        };
        for y in ys {
            for x in xs.clone() {
                if write_z {
                    self.raw_write(zb, x as usize, y as usize, b.z);
                }
                if !masked {
                    self.raw_write(fb, x as usize, y as usize, color);
                }
            }
        }
        true
    }

    #[inline(always)]
    pub(super) fn interpolate(&self, v: [Vertex; 3], wb: f64, wc: f64, z: u32) -> Vertex {
        // Interpolate differences so constant alpha and depth stay exact.
        // Independently rounded weights can otherwise sum to just under 1,
        // losing a unit on truncation and failing an equality test.
        let f = |get: &dyn Fn(Vertex) -> f64| {
            let base = get(v[0]);
            base + wb * (get(v[1]) - base) + wc * (get(v[2]) - base)
        };
        let mut p = v[2];
        let prim = self.prim();
        p.z = z;
        if prim & 32 != 0 {
            p.fog = f(&|v| v.fog as f64) as u8;
        }
        if prim & 8 != 0 && (v[0].rgba != p.rgba || v[1].rgba != p.rgba) {
            p.rgba = channels(|l| f(&|v| channel(v.rgba, l) as f64) as u32)
        }
        if prim & 16 != 0 {
            if prim & 256 != 0 {
                p.uv = core::array::from_fn(|i| f(&|v| v.uv[i] as f64) as u16);
                // A UV draw with variable LOD still interpolates Q. Uniform
                // draws have already been reduced to a fixed level.
                let ctx = (prim >> 9) as usize & 1;
                if self.regs[0x14 + ctx] & 1 == 0 && self.uses_lod(ctx) {
                    p.stq[2] = (f(&|v| f32::from_bits(v.stq[2]) as f64) as f32).to_bits();
                }
            } else {
                p.stq = core::array::from_fn(|i| {
                    (f(&|v| f32::from_bits(v.stq[i]) as f64) as f32).to_bits()
                });
            }
        }
        p
    }
    pub(super) fn copy_sprite(
        &mut self,
        fb: Surface,
        a: Vertex,
        b: Vertex,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
        [tex, origin, stride, mask, mode]: [u32; 5],
    ) {
        let src = Surface {
            format: 0,
            ..Surface::texture(tex as u64)
        };
        let x0 = (origin & 65535) as usize;
        let y0 = (origin >> 16) as usize;
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let preserve = (self.regs[0x4c + ctx] >> 32) as u32;
        let direct = preserve == 0
            && prim & 64 == 0
            && self.regs[0x4a + ctx] & 1 == 0
            && (fb.bits() != 16 || self.regs[0x45] & 1 == 0);
        let put = |gs: &mut Self, x: i32, y: i32, sample: u32| {
            let color = (sample & mask) | (b.rgba & !mask);
            let (x, y) = (x as usize, y as usize);
            if direct {
                let output = if fb.bits() == 16 {
                    pack16(color)
                } else {
                    color
                };
                gs.raw_write(fb, x, y, output);
            } else {
                let addr = fb.address(x, y);
                let old = gs.read_at(addr);
                gs.write_color(x, y, addr, color, old, preserve);
            }
        };
        if mode == 0 {
            for y in ys {
                let v = y0 + (y - a.y / 16) as usize * (stride >> 16) as usize;
                for x in xs.clone() {
                    let u = x0 + (x - a.x / 16) as usize * (stride & 65535) as usize;
                    put(self, x, y, self.raw_read(src, u, v));
                }
            }
            return;
        }
        let axis = |pos: i32, start: i32, end: i32, fixed: usize, delta: u32| {
            let offset = (pos - start / 16) as usize;
            let uv = fixed + offset * delta as usize / ((end - start) / 16) as usize;
            let first = (uv >> 4) as u16;
            Axis {
                first,
                next: first + 1,
                weight: if mode == 2 { uv as u8 & 15 } else { 0 },
            }
        };
        let mut columns = [Axis::default(); 2048];
        let columns = &mut columns[..xs.len()];
        for (x, u) in xs.clone().zip(columns.iter_mut()) {
            *u = axis(x, a.x, b.x, x0, stride & 65535);
        }
        for y in ys {
            let v = axis(y, a.y, b.y, y0, stride >> 16);
            for (x, &u) in xs.clone().zip(columns.iter()) {
                let sample = filtered(u, v, |x, y| self.raw_read(src, x, y));
                put(self, x, y, sample);
            }
        }
    }

    #[inline(always)]
    fn palette32(&self, base: usize, index: usize) -> u32 {
        // In CSM1 the five-bit CSA selects a group of 16 entries before
        // the index is added and bits 3 and 4 are exchanged. Cache only
        // addresses so a framebuffer alias can still change the colors.
        static OFFSETS: [u16; 31 * 16 + 256] = {
            let palette = Surface {
                base: 0,
                width: 1,
                format: 0,
            };
            let mut table = [0; 31 * 16 + 256];
            let mut n = 0;
            while n < table.len() {
                let idx = (n & !24) | ((n & 8) << 1) | ((n & 16) >> 1);
                table[n] = palette.scalar_address(idx % 16, idx / 16).0 as u16;
                n += 1;
            }
            table
        };
        let word = (base * 64 + OFFSETS[index] as usize) & 0xfffff;
        u32::from_le_bytes(self.vram.as_slice().as_chunks::<4>().0[word])
    }

    // PSMT8H samples the high byte of a 32-bit surface. An unscaled
    // lookup shares the destination's intra-block word order. Require
    // disjoint page ranges before changing the order of pixel visits.
    fn indexed_blocks(
        &mut self,
        a: Vertex,
        b: Vertex,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
    ) -> bool {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let frame = self.regs[0x4c + ctx];
        let fb = Surface::frame(frame);
        let mask = (frame >> 32) as u32;
        let tex = self.regs[6 + ctx];
        let src = Surface::texture(tex);
        if src.format != 27
            || !matches!(fb.format, 0 | 2 | 10)
            || fb.bits() == 16 && self.regs[0x45] & 1 != 0
            || tex >> 51 & 1023 != 0
            || !(tex >> 34 & 7 == 3 || tex >> 34 & 7 == 1 && b.rgba == 0x80808080)
            || self.linear_filter(ctx)
            || self.regs[8 + ctx] & 10 != 0
            || (xs.start | xs.end | ys.start | ys.end) & 7 != 0
            || xs.end as usize > src.width.min(fb.width) * 64
            || xs.end > 1 << (tex >> 26 & 15)
            || ys.end > 1 << (tex >> 30 & 15)
        {
            return false;
        }
        for (i, start, end) in [(0, a.x, b.x), (1, a.y, b.y)] {
            let u = i32::from(a.uv[i]) - start;
            if !(0..16).contains(&u) || i32::from(b.uv[i]) - end != u {
                return false;
            }
        }
        let palette = Surface {
            base: (tex >> 37) as usize & 16383,
            width: 1,
            format: 0,
        };
        let end = |s: Surface| {
            let height = if s.bits() == 16 { 64 } else { 32 };
            s.base + (ys.end as usize).div_ceil(height) * s.width * 32
        };
        if end(fb).max(end(src)).max(palette.base + 4) > 16384
            || end(fb) > src.base && end(src) > fb.base
            || end(fb) > palette.base && palette.base + 4 > fb.base
        {
            return false;
        }
        if mask == u32::MAX {
            return true;
        }
        let fba = (self.regs[0x4a + ctx] as u32) << 31;
        let colors: [u32; 256] = std::array::from_fn(|n| self.palette32(palette.base, n));
        let blend_rgb = prim & 64 != 0 && mask & 0xffffff != 0xffffff;
        let pabe = self.regs[0x49] & 1 != 0;
        let alpha = self.regs[0x42 + ctx];
        let clamp = self.regs[0x46] & 1 != 0;
        let color = |c: u32, old: u32| {
            let c = if blend_rgb && (!pabe || c >> 31 != 0) {
                blend(c, old, alpha, clamp)
            } else {
                c
            };
            (c | fba) & !mask | old & mask
        };
        for y in ys.step_by(8) {
            for x in xs.clone().step_by(8) {
                let (dest, shift, _) = fb.address(x as usize, y as usize);
                let (source, _, _) = src.address(x as usize, y as usize);
                self.dirty.mark(dest);
                let vram = self.vram.as_mut_slice().as_chunks_mut::<256>().0;
                let [dst, indices] = vram.get_disjoint_mut([dest / 64, source / 64]).unwrap();
                let pairs = dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(indices.as_chunks::<4>().0);
                if fb.bits() == 16 {
                    // The two 8-wide halves of a 16-bit block share
                    // word offsets. The high half starts at x + 8.
                    for (d, index) in pairs {
                        let bytes = &mut d[shift / 8..][..2];
                        let old = u16::from_le_bytes([bytes[0], bytes[1]]);
                        let c = color(colors[usize::from(index[3])], expand(u32::from(old), fb));
                        bytes.copy_from_slice(&(pack16(c) as u16).to_le_bytes());
                    }
                } else {
                    for (d, index) in pairs {
                        *d = color(colors[usize::from(index[3])], u32::from_le_bytes(*d))
                            .to_le_bytes();
                    }
                }
            }
        }
        true
    }

    // UV interpolation is separable for fixed-coordinate sprites. Cache
    // only coordinates for the general case. Framebuffer feedback, palettes and
    // wrapping still observe every earlier write in guest raster order.
    fn textured_sprite(
        &mut self,
        a: Vertex,
        b: Vertex,
        xs: std::ops::Range<i32>,
        ys: std::ops::Range<i32>,
    ) -> bool {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        if self.uses_lod(ctx) {
            return false;
        }
        let test = self.regs[0x47 + ctx];
        let zbuf = self.regs[0x4e + ctx];
        if self.regs[0x22] & 2 != 0
            || test & 0x4000 != 0
            || test & 65536 != 0 && (test >> 17 & 3 != 1 || zbuf >> 32 & 1 == 0)
        {
            return false;
        }
        // With depth writes disabled, FB_ONLY and passing fragments
        // have the same effect. No other alpha failure may use a block
        // fill because each source texel can produce different coverage.
        let check_alpha = test & 1 != 0 && test & 15 != 3 && test >> 12 & 3 != 1;
        if !check_alpha && self.indexed_blocks(a, b, xs.clone(), ys.clone()) {
            return true;
        }
        let frame = self.regs[0x4c + ctx];
        let fb = Surface::frame(frame);
        let mask = (frame >> 32) as u32;
        let tex = self.regs[6 + ctx];
        let alpha = self.regs[0x42 + ctx];
        // (A-B)*0 + Cd leaves RGB unchanged. With equal 16-bit texture
        // alpha values, filtering also cannot change the source alpha.
        // Restrict this to identity modulation and whole framebuffer blocks.
        let texa = self.regs[0x3b];
        if !check_alpha
            && fb.format == 0
            && (xs.start | xs.end | ys.start | ys.end) & 7 == 0
            && prim & 64 != 0
            && alpha & 0xf0 == 0x60
            && alpha >> 32 & 255 == 0
            && self.regs[0x49] & 1 == 0
            && matches!(Surface::texture(tex).format, 2 | 10)
            && tex >> 34 & 7 == 1
            && b.rgba == 0x80808080
            && texa & 0x8000 == 0
            && texa as u8 == (texa >> 32) as u8
        {
            let color = (texa as u32) << 24 | (self.regs[0x4a + ctx] as u32) << 31;
            self.masked_blocks(fb, xs, ys, color, mask | 0xffffff);
            return true;
        }
        let clamp = self.regs[8 + ctx];
        let linear = self.linear_filter(ctx);
        let axis = |i: usize, pos: i32, start: i32, end: i32| {
            let fixed = sprite_uv(a.uv[i], b.uv[i], pos * 16 - start, end - start);
            Axis::new(tex, clamp, linear, i, i32::from(fixed))
        };
        // The scissor limits the horizontal range to 2048 columns.
        let mut columns = [Axis::default(); 2048];
        let columns = &mut columns[..xs.len()];
        for (x, u) in xs.clone().zip(columns.iter_mut()) {
            *u = axis(0, x, a.x, b.x);
        }
        for y in ys {
            let v = axis(1, y, a.y, b.y);
            for (x, &u) in xs.clone().zip(columns.iter()) {
                let (x, y) = (x as usize, y as usize);
                let src = self.sample(tex, b.rgba, u, v);
                let mask = if check_alpha && !alpha_pass(test, src) {
                    if test >> 12 & 3 != 3 {
                        // KEEP or ZB_ONLY, with no depth write.
                        continue;
                    }
                    mask | 0xff000000 // RGB_ONLY
                } else {
                    mask
                };
                let addr = fb.address(x, y);
                let old = if prim & 64 != 0 || mask != 0 {
                    self.read_at(addr)
                } else {
                    0
                };
                self.write_color(x, y, addr, src, old, mask);
            }
        }
        true
    }

    fn texture(&self, ctx: usize, p: Vertex) -> u32 {
        if self.uses_lod(ctx) {
            let choice = self.choose(ctx, p.stq[2]);
            let at = |level| {
                let (tex, clamp) = self.level(ctx, level);
                let axis = |i: usize| {
                    let fixed = if self.prim() & 256 != 0 {
                        i32::from(p.uv[i]) >> level
                    } else {
                        project(tex, i, p.stq[i], p.stq[2]) as i32
                    };
                    Axis::new(tex, clamp, choice.linear, i, fixed)
                };
                self.filtered_texels(tex, axis(0), axis(1))
            };
            let first = at(choice.level);
            let color = if choice.fraction == 0 {
                first
            } else {
                bilinear([first, at(choice.level + 1), 0, 0], choice.fraction, 0)
            };
            return Self::combine(self.regs[6 + ctx], p.rgba, color);
        }
        let tex = self.regs[6 + ctx];
        let clamp = self.regs[8 + ctx];
        let linear = self.linear_filter(ctx);
        let axis = |i: usize| {
            let fixed = if self.prim() & 256 != 0 {
                p.uv[i] as i32
            } else {
                project(tex, i, p.stq[i], p.stq[2]) as i32
            };
            Axis::new(tex, clamp, linear, i, fixed)
        };
        self.sample(tex, p.rgba, axis(0), axis(1))
    }

    // Keep the format constant inside each read so the compiler can
    // specialize the swizzle and alpha expansion for every filter tap.
    // Palette entries still come from live VRAM for framebuffer feedback.
    #[inline(always)]
    fn direct_taps<const FORMAT: u8>(&self, surface: Surface, h: Axis, v: Axis) -> u32 {
        filtered(h, v, |x, y| {
            let fmt = Surface {
                format: FORMAT,
                ..surface
            };
            self.expand_texel(self.raw_read(fmt, x, y), fmt)
        })
    }

    #[inline(always)]
    fn indexed_taps<const FORMAT: u8>(&self, tex: u64, h: Axis, v: Axis) -> u32 {
        let base = (tex >> 37) as usize & 16383;
        let start = ((tex >> 56) as usize & 31) * 16;
        filtered(h, v, |x, y| {
            let surface = Surface {
                format: FORMAT,
                ..Surface::texture(tex)
            };
            let index = self.raw_read(surface, x, y) as u8;
            self.palette32(base, start + usize::from(index))
        })
    }

    #[inline(always)]
    fn indexed_row<const FORMAT: u8>(&self, tex: u64, horizontal: Axis, vertical: Axis) -> u32 {
        // CSM2 stores its 16-bit colors on one row selected by TEXCLUT.
        let clut = self.regs[0x1c];
        let palette = Surface {
            base: (tex >> 37) as usize & 16383,
            width: clut as usize & 63,
            format: 2,
        };
        let start = (((clut >> 6) as usize & 63) + ((tex >> 56) as usize & 31)) * 16;
        let row = (clut >> 12) as usize & 1023;
        // Within a PSMCT16 row, X and Y select disjoint block and
        // halfword bits. Add the row base once before filtering.
        static COLUMNS: [u32; 2048] = {
            let s = Surface {
                base: 0,
                width: 1,
                format: 2,
            };
            let mut offsets = [0; 2048];
            let mut x = 0;
            while x < offsets.len() {
                let (word, shift, _) = s.scalar_address(x, 0);
                offsets[x] = (word * 2 + shift / 16) as u32;
                x += 1;
            }
            offsets
        };
        let origin = palette.address(0, row).0 * 2;
        filtered(horizontal, vertical, |x, y| {
            let src = Surface {
                format: FORMAT,
                ..Surface::texture(tex)
            };
            let index = self.raw_read(src, x, y) as u8;
            let at = (origin + COLUMNS[start + usize::from(index)] as usize) & 0x1fffff;
            let bytes = self.vram.as_slice().as_chunks::<2>().0[at];
            self.expand_texel(
                u32::from(u16::from_le_bytes(bytes)),
                Surface {
                    format: 2,
                    ..palette
                },
            )
        })
    }

    fn sample(&self, tex: u64, rgba: u32, horizontal: Axis, vertical: Axis) -> u32 {
        Self::combine(tex, rgba, self.filtered_texels(tex, horizontal, vertical))
    }

    fn filtered_texels(&self, tex: u64, horizontal: Axis, vertical: Axis) -> u32 {
        let surface = Surface::texture(tex);
        if tex >> 51 & 31 == 0 && matches!(surface.format, 19 | 20 | 27 | 36 | 44) {
            match surface.format {
                19 => self.indexed_taps::<19>(tex, horizontal, vertical),
                20 => self.indexed_taps::<20>(tex, horizontal, vertical),
                27 => self.indexed_taps::<27>(tex, horizontal, vertical),
                36 => self.indexed_taps::<36>(tex, horizontal, vertical),
                _ => self.indexed_taps::<44>(tex, horizontal, vertical),
            }
        } else if tex >> 51 & 31 == 18 && matches!(surface.format, 19 | 20) {
            if surface.format == 19 {
                self.indexed_row::<19>(tex, horizontal, vertical)
            } else {
                self.indexed_row::<20>(tex, horizontal, vertical)
            }
        } else {
            // The format fixes both the swizzle and alpha expansion.
            // Read and expand each texel before filtering.
            match surface.format {
                0 => self.direct_taps::<0>(surface, horizontal, vertical),
                1 => self.direct_taps::<1>(surface, horizontal, vertical),
                2 => self.direct_taps::<2>(surface, horizontal, vertical),
                10 => self.direct_taps::<10>(surface, horizontal, vertical),
                0x31 => self.direct_taps::<0x31>(surface, horizontal, vertical),
                0x32 => self.direct_taps::<0x32>(surface, horizontal, vertical),
                _ => filtered(horizontal, vertical, |x, y| self.texel(tex, surface, x, y)),
            }
        }
    }

    fn combine(tex: u64, rgba: u32, color: u32) -> u32 {
        match tex >> 34 & 7 {
            3 => return color,
            2 => return color & 0xffffff | rgba & 0xff000000,
            1 if rgba == 0x80808080 => return color,
            0 if rgba & 0xffffff == 0x808080 => return color & 0xffffff | rgba & 0xff000000,
            _ => (),
        }
        channels(|l| {
            let (v, t) = (channel(rgba, l), channel(color, l));
            if l == 3 && tex & (1 << 34) == 0 {
                return v;
            }
            match (tex >> 35 & 3, l) {
                (0, _) => (v * t / 128).min(255),
                (1, _) | (3, 3) => t,
                (2, 3) => (v + t).min(255),
                _ => (v * t / 128 + (rgba >> 24)).min(255),
            }
        })
    }
    fn texel(&self, tex: u64, surface: Surface, x: usize, y: usize) -> u32 {
        let mut raw = self.raw_read(surface, x, y);
        let mut fmt = surface;
        if fmt.bits() <= 8 {
            let clut = self.regs[0x1c];
            let window = tex & (1 << 55) != 0;
            fmt = Surface {
                base: (tex >> 37) as usize & 16383,
                width: if window { clut as usize & 63 } else { 1 },
                format: (tex >> 51) as u8 & 15,
            };
            let mut idx = raw as usize + ((tex >> 56) as usize & 31) * 16;
            if window {
                raw = self.raw_read(
                    fmt,
                    ((clut >> 6) as usize & 63) * 16 + idx,
                    (clut >> 12) as usize & 1023,
                )
            } else {
                idx = (idx & !24) | (idx & 8) << 1 | (idx & 16) >> 1;
                raw = self.raw_read(fmt, idx % 16, idx / 16)
            }
        }
        self.expand_texel(raw, fmt)
    }

    #[inline]
    fn expand_texel(&self, raw: u32, fmt: Surface) -> u32 {
        let mut color = expand(raw, fmt);
        if fmt.bits() == 16 || fmt.bits() == 24 {
            let a = self.regs[0x3b];
            let alpha = if a & 0x8000 != 0 && raw == 0 {
                0
            } else if fmt.bits() == 16 && raw & 32768 != 0 {
                a >> 32
            } else {
                a
            };
            color = color & 0xffffff | (alpha as u32) << 24;
        }
        color
    }
    fn pixel(&mut self, x: i32, y: i32, p: Vertex) {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let sc = self.regs[0x40 + ctx];
        if x < (sc as i32 & 2047)
            || x > ((sc >> 16) as i32 & 2047)
            || y < ((sc >> 32) as i32 & 2047)
            || y > ((sc >> 48) as i32 & 2047)
        {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if self.regs[0x22] & 3 == 2 + (y & 1) as u64 {
            return;
        }
        self.fragment(x, y, p.z, |_| p);
    }

    // Triangles can delay interpolation of color, fog and texture
    // coordinates until both destination tests have passed. Points,
    // lines and sprites already have a vertex at this point.
    fn fragment(&mut self, x: usize, y: usize, z: u32, vertex: impl FnOnce(&Self) -> Vertex) {
        self.shade(x, y, z, None, vertex);
    }

    fn shade(
        &mut self,
        x: usize,
        y: usize,
        z: u32,
        coverage: Option<u8>,
        vertex: impl FnOnce(&Self) -> Vertex,
    ) {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let frame = self.regs[0x4c + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let fb = Surface::frame(frame);
        let zb = Surface {
            base: (zbuf as usize & 511) * 32,
            width: fb.width,
            format: 0x30 | ((zbuf >> 24) as u8 & 15),
        };
        // Reuse the swizzled addresses for the tests and writes. The
        // color mask needs the original pixel even if depth aliases it.
        let depth = zb.address(x, y);
        // These tests depend only on the destination. Reject covered
        // fragments before doing up to eight texture and palette reads.
        let test = self.regs[0x47 + ctx];
        if test & 65536 != 0 {
            match test >> 17 & 3 {
                0 => return,
                2 if z < self.read_at(depth) => return,
                3 if z <= self.read_at(depth) => return,
                _ => (),
            }
        }
        let addr = fb.frame_address(x, y, zb, depth);
        // RGB_ONLY on a failed alpha test preserves destination alpha
        // even when FRAME enables every bit. Read before writing depth
        // in case the color and depth surfaces overlap.
        let rgb_only = test & 0x3001 == 0x3001;
        let old = if coverage.is_some()
            || rgb_only
            || prim & 64 != 0
            || frame >> 32 != 0
            || test & 0x4000 != 0
        {
            self.read_at(addr)
        } else {
            0
        };
        if test & 0x4000 != 0
            && fb.bits() != 24
            && (expand(old, fb) >> 31) != ((test >> 15) as u32 & 1)
        {
            return;
        }
        let p = vertex(self);
        let mut src = if prim & 16 != 0 {
            self.texture(ctx, p)
        } else {
            p.rgba
        };
        if prim & 32 != 0 {
            let fog = self.regs[0x3d] as u32;
            src = channels(|l| {
                if l == 3 {
                    src >> 24
                } else {
                    (channel(src, l) * p.fog as u32 + channel(fog, l) * (255 - p.fog as u32)) / 255
                }
            })
        }
        // Coverage replaces alpha after texture and fog, before the pixel
        // tests. With ABE, translucent sources retain their own alpha.
        if let Some(cov) = coverage
            && (prim & 64 == 0 || src >> 24 == 128)
        {
            src = (src & 0xffffff) | (u32::from(cov) << 24);
        }
        let mut mask = (frame >> 32) as u32;
        let mut write_z = test & 65536 != 0
            && zbuf >> 32 & 1 == 0
            && coverage.is_none_or(|cov| cov == 128 && prim & 7 >= 3);
        if !alpha_pass(test, src) {
            match test >> 12 & 3 {
                0 => return,
                1 => write_z = false,
                2 => mask = u32::MAX,
                _ => {
                    mask |= 0xff000000;
                    write_z = false
                }
            }
        }
        if write_z {
            self.write_at(depth, p.z)
        }
        self.write_color(x, y, addr, src, old, mask);
    }

    #[inline(always)]
    pub(super) fn write_color(
        &mut self,
        x: usize,
        y: usize,
        addr: (usize, usize, u32),
        mut src: u32,
        old: u32,
        mut mask: u32,
    ) {
        if mask == u32::MAX {
            return;
        }
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let fb = Surface::frame(self.regs[0x4c + ctx]);
        let dst = expand(old, fb);
        if (prim & 64 != 0 || self.aa1(prim & 7))
            && mask & 0xffffff != 0xffffff
            && (self.regs[0x49] & 1 == 0 || src >> 31 != 0)
        {
            let alpha = self.regs[0x42 + ctx];
            src = blend(src, dst, alpha, self.regs[0x46] & 1 != 0);
        }
        if self.regs[0x4a + ctx] & 1 != 0 {
            src |= 1 << 31
        }
        if fb.bits() == 16 {
            if self.regs[0x45] & 1 != 0 {
                let index = (y & 3) * 4 + (x & 3);
                let bias = ((self.regs[0x44] >> (4 * index)) as i32) << 29 >> 29;
                src = channels(|l| {
                    if l == 3 {
                        return src >> 24;
                    }
                    let adjusted = channel(src, l) as i32 + bias;
                    if self.regs[0x46] & 1 != 0 {
                        adjusted.clamp(0, 255) as u32
                    } else {
                        adjusted as u32
                    }
                })
            }
            src = pack16(src);
            mask = pack16(mask)
        }
        self.write_at(addr, src & !mask | old & mask)
    }
}

#[test]
fn sprite_alpha_failures_match_individual_pixels() {
    let mut fast = super::Reference::new().unwrap();
    let mut slow = super::Reference::new().unwrap();
    let r = fast.raster.as_mut().unwrap();
    let reference = slow.raster.as_mut().unwrap();
    let a = Vertex::default();
    let b = Vertex {
        x: 512,
        y: 256,
        uv: [512, 256],
        rgba: 0x80808080,
        ..Vertex::default()
    };
    for gs in [&mut *r, &mut *reference] {
        gs.regs[0x1a] = 1;
        gs.regs[0x40] = 31 << 16 | 15 << 48;
        gs.regs[0x42] = 0x44;
        gs.regs[0x4e] = 1 << 32;
        gs.regs[0x4a] = 1;
        gs.regs[6] = 256 | 1 << 14 | 5 << 26 | 4 << 30 | 3 << 34;
        for y in 0..16 {
            for x in 0..32 {
                let alpha = [0, 127, 128, 255][(x + y) & 3];
                gs.raw_write(Surface::texture(gs.regs[6]), x, y, alpha << 24 | 0x113355);
            }
        }
    }
    for (format, blend, mask) in [(0, 0, 0), (1, 64, 255), (2, 0, 0), (10, 64, 0xff00)] {
        for fail in 0..4 {
            for compare in [0, 1, 6] {
                for gs in [&mut *r, &mut *reference] {
                    gs.regs[0] = 0x116 | blend;
                    gs.regs[0x47] = 0x30001 | compare << 1 | 127 << 4 | fail << 12;
                    gs.regs[0x4c] = 1 << 16 | format << 24 | mask << 32;
                    gs.vram.as_mut_slice()[..8192].fill(0x42);
                    gs.dirty.0.fill(0);
                }
                assert!(r.textured_sprite(a, b, 0..32, 0..16));
                for y in 0..16 {
                    for x in 0..32 {
                        let uv = [(x * 16) as u16, (y * 16) as u16];
                        reference.pixel(x, y, Vertex { uv, ..b });
                    }
                }
                assert_eq!(r.dirty.0, reference.dirty.0);
                assert!(r.vram.as_slice() == reference.vram.as_slice());
            }
        }
    }
}

#[test]
fn high_byte_palette_blocks_match_the_pixel_pipeline() {
    let mut fast = super::Reference::new().unwrap();
    let mut slow = super::Reference::new().unwrap();
    let r = fast.raster.as_mut().unwrap();
    let reference = slow.raster.as_mut().unwrap();
    let tex = 257 | 2 << 14 | 27 << 20 | 7 << 26 | 7 << 30 | 3 << 34 | 1023 << 37;
    let a = Vertex {
        uv: [8, 8],
        ..Vertex::default()
    };
    let b = Vertex {
        x: 2048,
        y: 1536,
        uv: [2056, 1544],
        rgba: 0x80808080,
        ..Vertex::default()
    };
    for gs in [&mut *r, &mut *reference] {
        for (i, v) in gs.vram.as_mut_slice().iter_mut().enumerate() {
            *v = (i ^ (i >> 2) ^ (i >> 9) ^ (i >> 15)) as u8;
        }
        gs.regs[0x1a] = 1;
        gs.regs[0] = 0x156;
        gs.regs[6] = tex;
        gs.regs[0x40] = 127 << 16 | 95 << 48;
        gs.regs[0x47] = 0x30000;
        gs.regs[0x4e] = 1 << 32;
    }
    for fmt in [0, 2, 10] {
        for (mask, alpha, pabe, clamp) in [
            (0, 0x44, 0, 0),
            (0xffffff, 0x48, 0, 1),
            (0x40ff0329, 0x8000000062, 1, 1),
            (0xff000000, 0x54, 0, 1),
            (0xffffffff, 0, 0, 0),
        ] {
            for gs in [&mut *r, &mut *reference] {
                gs.dirty.0.fill(0);
                gs.regs[0x4c] = 2 << 16 | fmt << 24 | mask << 32;
                gs.regs[0x42] = alpha;
                gs.regs[0x46] = clamp;
                gs.regs[0x49] = pabe;
                gs.regs[0x4a] = pabe;
            }
            assert!(r.indexed_blocks(a, b, 8..120, 8..88));
            for y in 8..88 {
                for x in 8..120 {
                    reference.pixel(
                        x,
                        y,
                        Vertex {
                            uv: [(16 * x + 8) as u16, (16 * y + 8) as u16],
                            ..b
                        },
                    );
                }
            }
            assert_eq!(r.dirty.0, reference.dirty.0);
            assert!(
                r.vram.as_slice() == reference.vram.as_slice(),
                "{fmt} {mask:x} {alpha:x}"
            );
        }
    }
    // A draw may modify its own indices or palette, even across VRAM wrap.
    for base in [8, 31, 511] {
        r.regs[0x4c] = base | 2 << 16;
        assert!(!r.indexed_blocks(a, b, 8..120, 8..88));
    }
    r.regs[0x4c] = 2 << 16;
    assert!(!r.indexed_blocks(a, b, 9..120, 8..88));
    assert!(!r.indexed_blocks(Vertex { uv: [16, 8], ..a }, b, 8..120, 8..88));
    r.regs[0x14] = 32;
    assert!(!r.indexed_blocks(a, b, 8..120, 8..88));
}

#[test]
fn complete_color_and_depth_blocks_match_individual_writes() {
    let mut fast = super::Reference::new().unwrap();
    let mut slow = super::Reference::new().unwrap();
    let a = fast.raster.as_mut().unwrap();
    let b = slow.raster.as_mut().unwrap();
    for r in [&mut *a, &mut *b] {
        for (i, byte) in r.vram.as_mut_slice().iter_mut().enumerate() {
            *byte = (i ^ (i >> 9)) as u8;
        }
        r.regs[0x1a] = 1;
        r.regs[0] = 0x46;
        r.regs[0x40] = 127 << 16 | 95 << 48;
        r.regs[0x4a] = 1;
    }
    let v = Vertex {
        z: 0xff123456,
        rgba: 0x8045d1bc,
        ..Vertex::default()
    };
    for fmt in [0, 1, 2, 10] {
        for (alpha, test, mask) in [
            (0x44, 0x30000, 0),
            (0x8000000064, 0x3000b, 0x8028f038),
            (0x60, 0x31001, 0x40208010),
            (0xaa, 0x33001, 0),
            (0x54, 0x32001, 0),
            (0x44, 0x30000, 0xffffffff),
            (0x44, 0x30001, 0),
        ] {
            for r in [&mut *a, &mut *b] {
                r.dirty.0.fill(0);
                r.regs[0x4c] = 2 << 16 | fmt << 24 | mask << 32;
                r.regs[0x4e] = 100 | fmt << 24;
                r.regs[0x42] = alpha;
                r.regs[0x47] = test;
            }
            assert!(a.clear_blocks(v, 16..112, 8..88));
            for y in 8..88 {
                for x in 16..112 {
                    b.pixel(x, y, v);
                }
            }
            assert_eq!(a.dirty.0, b.dirty.0);
            assert!(
                a.vram.as_slice() == b.vram.as_slice(),
                "{fmt} {alpha:x} {test:x}"
            );
        }
    }
    a.regs[0x47] = 0x30000;
    a.regs[0x4e] = 0;
    assert!(!a.clear_blocks(v, 0..128, 0..64)); // shared pages
    a.regs[0x4e] = 100;
    assert!(!a.clear_blocks(v, 8..128, 0..64)); // half a 16-bit block
    a.regs[0x45] = 1;
    assert!(!a.clear_blocks(v, 0..128, 0..64)); // per-pixel dither
}

#[test]
fn fixed_sprite_coordinates_hit_exact_rows_in_both_directions() {
    for y in 0..448 {
        let row = (y * 16) as u16;
        assert_eq!(sprite_uv(0, 7168, y * 16, 7168), row);
        assert_eq!(sprite_uv(7168, 0, y * 16 - 7168, -7168), row);
        assert_eq!(sprite_uv(8, 7176, y * 16, 7168), row + 8);
    }
}

#[test]
fn packed_bilinear_matches_four_independent_channels() {
    let mut seed = 29u32;
    for _ in 0..64 {
        let taps = core::array::from_fn(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        });
        for u in 0..16 {
            for v in 0..16 {
                let independent = channels(|l| {
                    let [a, b, c, d] = taps.map(|p| channel(p, l));
                    ((a * (16 - u) + b * u) * (16 - v) + (c * (16 - u) + d * u) * v) >> 8
                });
                assert_eq!(bilinear(taps, u, v), independent);
            }
        }
    }
}

#[test]
fn spans_match_individual_edge_tests_for_both_windings() {
    let mut seed = 103u32;
    let mut coord = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as i32 >> 22) + 256
    };
    for n in 0..640 {
        let [a, mut b, c] = core::array::from_fn(|_| Vertex {
            x: coord(),
            y: coord(),
            ..Vertex::default()
        });
        if n % 4 == 0 {
            b.y = a.y;
        }
        if n % 4 == 1 {
            b.x = a.x;
        }
        let area = edge(a, b, c.x, c.y);
        if area == 0 {
            continue;
        }
        for y in 0..32 {
            let span = triangle_span([a, b, c], area, 3..32, y);
            for x in 3..32 {
                let inside = [(b, c), (c, a), (a, b)].into_iter().all(|(u, v)| {
                    let e = edge(u, v, x * 16, y * 16) * area.signum();
                    let (u, v) = if area < 0 { (v, u) } else { (u, v) };
                    e > 0 || e == 0 && (v.y < u.y || v.y == u.y && v.x >= u.x)
                });
                assert_eq!(span.contains(&x), inside);
            }
        }
    }
}

#[test]
fn packed_blends_match_signed_math_including_overbright_factors() {
    let mut seed = 79u32;
    for _ in 0..128 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        for a in 0..=255u32 {
            let src = seed & 0xffffff | a << 24;
            let dst = seed.rotate_right(12) & 0xffffff | (255 - a) << 24;
            for control in [
                0x44, 0x54, 0x64, 0x74, 0x48, 0x58, 0x68, 0x78, 0x88, 0x98, 0xa8, 0xb8, 0x89, 0x99,
                0xa9, 0xb9, 0x4a, 0x46, 0x11, 0x04, 0x42, 0x52, 0x62, 0xf3,
            ] {
                let alpha = control | u64::from(a) << 32;
                for clamp in [false, true] {
                    assert_eq!(
                        blend(src, dst, alpha, clamp),
                        blend_general(src, dst, alpha, clamp)
                    );
                }
            }
        }
    }
}

#[test]
fn indexed_taps_observe_palette_banks_windows_and_writes() {
    let mut gs = super::Reference::new().unwrap();
    let r = gs.raster.as_mut().unwrap();
    r.regs[0x3b] = 0x9a0000804f;
    for format in [19, 20, 27, 36, 44] {
        for palette in [0, 18] {
            for bank in [0, 1, 15, 16, 31] {
                let tex = 1024
                    | (2 << 14)
                    | (format << 20)
                    | (3 << 34)
                    | (0x3fff << 37)
                    | (palette << 51)
                    | (bank << 56);
                let src = Surface::texture(tex);
                for clut in [0, 1 | (3 << 6) | (63 << 12), 0x3fffff] {
                    r.regs[0x1c] = clut;
                    let colors = Surface {
                        format: (palette & 15) as u8,
                        base: 0x3fff,
                        width: if palette == 0 { 1 } else { clut as usize & 63 },
                    };
                    for n in 0..=255u32 {
                        r.raw_write(src, 0, 0, n);
                        let idx = r.raw_read(src, 0, 0) as usize + bank as usize * 16;
                        let (x, y) = if palette == 0 {
                            let swapped = (idx & !24) | (idx & 8) << 1 | (idx & 16) >> 1;
                            (swapped % 16, swapped / 16)
                        } else {
                            (((clut >> 6) as usize & 63) * 16 + idx, clut as usize >> 12)
                        };
                        for value in [0, n.wrapping_mul(0x1234567) | 0x8000] {
                            r.raw_write(colors, x, y, value);
                            let tap = Axis::default();
                            assert_eq!(r.sample(tex, 0, tap, tap), r.texel(tex, src, 0, 0));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn filtered_texels_match_four_reads_at_page_and_clamp_edges() {
    let mut gs = super::Reference::new().unwrap();
    let r = gs.raster.as_mut().unwrap();
    let mut seed = 9u32;
    for b in r.vram.as_mut_slice().as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        b.copy_from_slice(&seed.to_le_bytes());
    }
    r.regs[0x3b] = 0xf00000804f;
    r.regs[0x1c] = 4 | (13 << 6) | (127 << 12);
    let window = (18 << 51) | (31 << 56);
    for (format, palette) in [0, 1, 2, 10, 19, 20, 27, 36, 44, 48, 49, 50, 58]
        .into_iter()
        .map(|f| (f, 0))
        .chain([(19, window), (20, window)])
    {
        let tex = palette | (3u64 << 34) | (0x3ffdu64 << 37) | (format << 20) | (4 << 14);
        let surface = Surface::texture(tex);
        for (x, y, right, bottom) in [
            (63, 31, 64, 32),
            (127, 63, 0, 0),
            (3, 8, 3, 9),
            (7, 2, 8, 2),
        ] {
            let taps = [(x, y), (right, y), (x, bottom), (right, bottom)]
                .map(|(a, b)| r.texel(tex, surface, a, b));
            for u in [0, 1, 8, 15] {
                for v in [0, 7, 8, 15] {
                    let h = Axis {
                        first: x as u16,
                        next: right as u16,
                        weight: u,
                    };
                    let k = Axis {
                        first: y as u16,
                        next: bottom as u16,
                        weight: v,
                    };
                    assert_eq!(
                        r.sample(tex, 0, h, k),
                        bilinear(taps, u.into(), v.into()),
                        "format={format} u={u} v={v}"
                    );
                }
            }
        }
    }
}

#[test]
fn triangle_depth_and_scan_masks_match_per_pixel_tests() {
    let mut fast = super::Reference::new().unwrap();
    let mut slow = super::Reference::new().unwrap();
    let r = fast.raster.as_mut().unwrap();
    let reference = slow.raster.as_mut().unwrap();
    let [a, b, c] = [
        (-31, 9, 3, 0xff302010),
        (497, 503, 439, 0x71203040),
        (655, -63, 215, 0x94113017),
    ]
    .map(|(x, y, z, rgba)| Vertex {
        x,
        y,
        z,
        rgba,
        ..Vertex::default()
    });
    let area = edge(a, b, c.x, c.y);
    for (test, mask) in [
        (0, 0),
        (0x10000, 0),
        (0x30000, 0),
        (0x30000, 1),
        (0x50000, 0),
        (0x70000, 1),
        (0x5c000, 0),
    ] {
        for scan in [0, 2, 3] {
            for gs in [&mut *r, &mut *reference] {
                gs.regs[0] = 3 | 8 | 64 | 512;
                gs.regs[0x22] = scan;
                gs.regs[0x41] = 3 | 28 << 16 | 2 << 32 | 25 << 48;
                gs.regs[0x43] = 0x44;
                gs.regs[0x48] = test;
                gs.regs[0x4d] = 1 << 16;
                gs.regs[0x4f] = 1 | mask << 32;
                let fb = Surface::frame(gs.regs[0x4d]);
                let zb = Surface {
                    base: 32,
                    width: 1,
                    format: 0x30,
                };
                for y in 0..32 {
                    for x in 0..32 {
                        gs.raw_write(fb, x, y, 0x2468ac | (x as u32) << 31);
                        gs.raw_write(zb, x, y, 170);
                    }
                }
                gs.dirty.0.fill(0);
            }
            r.primitive(3, [a, b, c]);
            for y in 0..32 {
                for x in triangle_span([a, b, c], area, 0..32, y) {
                    let wb = edge(c, a, x * 16, y * 16) as f64 / area as f64;
                    let wc = edge(a, b, x * 16, y * 16) as f64 / area as f64;
                    let z = (3. + wb * 436. + wc * 212.) as u32;
                    let p = reference.interpolate([a, b, c], wb, wc, z);
                    reference.pixel(x, y, p);
                }
            }
            assert_eq!(r.dirty.0, reference.dirty.0);
            assert!(
                r.vram.as_slice() == reference.vram.as_slice(),
                "test={test:x} mask={mask} scan={scan}"
            );
        }
    }
}

#[test]
fn rgb_only_alpha_failure_preserves_alpha_without_a_frame_mask() {
    let mut gs = super::Reference::new().unwrap();
    let r = gs.raster.as_mut().unwrap();
    let rgba = 0x0012_34ef;
    for (format, color, alpha) in [(0, rgba, 0xab00_0000), (2, pack16(rgba), 0x8000)] {
        r.regs[0x4c] = 511 | 3 << 16 | format << 24;
        r.regs[0x4e] = format << 24;
        let fb = Surface::frame(r.regs[0x4c]);
        for (test, expected) in [(0x3001, color | alpha), (0x3000, color)] {
            r.regs[0x47] = test;
            r.raw_write(fb, 72, 65, alpha | 123);
            r.fragment(72, 65, 0, |_| Vertex {
                rgba,
                ..Vertex::default()
            });
            assert_eq!(r.raw_read(fb, 72, 65), expected);
        }
    }
}

#[test]
fn masked_color_uses_the_old_pixel_but_keeps_an_aliased_depth_write() {
    let mut gs = super::Reference::new().unwrap();
    let r = gs.raster.as_mut().unwrap();
    // Rendering to a depth format as color makes the two surfaces
    // overlap at the origin. The color mask selects the pre-test pixel.
    // Bits outside the 16- or 24-bit surface keep the new depth.
    let z = Surface {
        base: 0,
        width: 1,
        format: 0x30,
    };
    r.regs[0x4e] = 0;
    r.regs[0x47] = 0x30000;
    let old = 0xdead_a51b;
    let rgba = 0x0012_34ef;
    let depth = 0x1234_5678;
    for (format, expected) in [
        (
            0x32,
            depth & 0xffff0000 | old & 0x801f | pack16(rgba) & 0x7fe0,
        ),
        (0x31, depth & 0xff000000 | old & 0xff | rgba & 0xffff00),
    ] {
        r.regs[0x4c] = (1 << 16) | (format << 24) | (0x800000ff << 32);
        r.raw_write(z, 0, 0, old);
        r.fragment(0, 0, depth, |_| Vertex {
            z: depth,
            rgba,
            ..Vertex::default()
        });
        assert_eq!(r.raw_read(z, 0, 0), expected);
    }
}
