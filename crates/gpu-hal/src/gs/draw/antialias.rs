//! Single-pass edge coverage. GS User's Manual §3.6 and Supplement §2.
//! Screen coordinates are in sixteenths. Widen a segment by one pixel
//! along its minor axis, so a 45-degree edge is not widened by sqrt(2).
use super::{Raster, Vertex, depth_at, edge};

impl Raster {
    #[inline]
    pub(in crate::gs) fn aa1(&self, kind: u64) -> bool {
        self.prim() & 128 != 0 && matches!(kind, 1..=5)
    }

    // Lines expand to both sides. Each pair of adjacent pixels shares
    // attributes along the major axis, including the original depth test.
    pub(super) fn aa_line(&mut self, a: Vertex, b: Vertex) {
        let Some(bounds) = self.pixels(1, &[a, b]) else {
            return;
        };
        let vertical = (b.x - a.x).abs() <= (b.y - a.y).abs();
        let axes = |v: Vertex| if vertical { (v.y, v.x) } else { (v.x, v.y) };
        let (first, base) = axes(a);
        let (last, end) = axes(b);
        let length = i64::from(last - first);
        if length == 0 {
            return;
        }
        let (lo, hi) = bounds[vertical as usize];
        let (left, right) = bounds[!vertical as usize];
        let unit = length.abs() * 16;
        for major in lo..=hi {
            let offset = (major as i64 * 16 - i64::from(first)) * length.signum();
            if !(0..length.abs()).contains(&offset) {
                continue;
            }
            let position = i64::from(base) * length.abs() + offset * i64::from(end - base);
            let minor = position.div_euclid(unit);
            let remainder = position.rem_euclid(unit);
            let t = offset as f64 / length.abs() as f64;
            let z = depth_at([a, b, b], t, 0.);
            for (index, part) in [(minor, unit - remainder), (minor + 1, remainder)] {
                if index < left as i64 || index > right as i64 {
                    continue;
                }
                let (x, y) = if vertical {
                    (index as usize, major)
                } else {
                    (major, index as usize)
                };
                self.aa_sample(x, y, (part * 128 / unit).min(127) as u8, z, |r| {
                    r.interpolate([a, b, b], t, 0., z)
                });
            }
        }
    }

    // Coverage is one in the interior and falls to zero across each
    // expanded edge. At corners take the smallest of the three ramps.
    // Use the original edges for interpolation, including on the fringe.
    pub(super) fn aa_triangle(&mut self, v @ [a, b, c]: [Vertex; 3]) {
        let area = edge(a, b, c.x, c.y);
        if area == 0 {
            return;
        }
        let Some([(left, right), (top, bottom)]) = self.pixels(3, &v) else {
            return;
        };
        let width = [(b, c), (c, a), (a, b)]
            .map(|(p, q)| i64::from((p.x - q.x).abs().max((p.y - q.y).abs())) * 16);
        for y in top..=bottom {
            let sy = y as i32 * 16;
            for x in super::clipped_span::<true>(v, area, left as i32..(right + 1) as i32, y as i32)
            {
                let sx = x * 16;
                let weights = [edge(b, c, sx, sy), edge(c, a, sx, sy), edge(a, b, sx, sy)];
                let mut coverage = 128;
                for (e, w) in weights.into_iter().zip(width) {
                    let d = e * area.signum();
                    if d <= -w {
                        coverage = 0;
                        break;
                    }
                    if d < 0 {
                        coverage = coverage.min(((w + d) * 128 / w) as u8);
                    }
                }
                if coverage == 0 {
                    continue;
                }
                let wb = weights[1] as f64 / area as f64;
                let wc = weights[2] as f64 / area as f64;
                let z = depth_at(v, wb, wc);
                self.aa_sample(x as usize, y, coverage, z, |r| r.interpolate(v, wb, wc, z));
            }
        }
    }

    fn aa_sample(
        &mut self,
        x: usize,
        y: usize,
        cov: u8,
        z: u32,
        vertex: impl FnOnce(&Self) -> Vertex,
    ) {
        if cov != 0 && self.regs[0x22] & 3 != 2 + (y & 1) as u64 {
            self.shade(x, y, z, Some(cov), vertex);
        }
    }
}
