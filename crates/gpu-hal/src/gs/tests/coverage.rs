//! Which pixels a triangle covers. The bin and draw kernels compute that in 32
//! bits when `near` holds. Mirrors with checked arithmetic, which panic where
//! a shader would wrap, must agree with the 64-bit edges of the software
//! rasterizer up to those limits.
use super::super::batch::near;
use super::super::draw::{edge, triangle_span};
use super::super::{Reference, Vertex};
use super::{backends, random};

type Point = [i32; 2];

fn minus(a: Point, b: Point) -> Point {
    [0, 1].map(|i| a[i].checked_sub(b[i]).unwrap())
}

/// As cross32 in ps2_gs_batch.glsl.
fn cross(d: Point, q: Point) -> i32 {
    let [x, y] = [d[0].checked_mul(q[1]), d[1].checked_mul(q[0])].map(Option::unwrap);
    x.checked_sub(y).unwrap()
}

/// As nearTriangle in ps2_gs_batch.glsl.
struct Triangle {
    corners: [Point; 3],
    edges: [Point; 3],
    area: i32,
}

impl Triangle {
    fn new(vertices: [Vertex; 3]) -> Self {
        // A record holds the low 16 bits of a coordinate in one place.
        let corners = vertices.map(|v| [v.x, v.y].map(|c| i32::from(c as i16)));
        let [a, b, c] = corners;
        let area = cross(minus(b, a), minus(c, a));
        let turn = if area < 0 { -1 } else { 1 };
        let edges = [(a, b), (b, c), (c, a)].map(|(from, to)| minus(to, from).map(|v| v * turn));
        Self {
            corners,
            edges,
            area: area * turn,
        }
    }

    fn side(&self, i: usize, pixel: Point) -> i32 {
        cross(self.edges[i], minus(pixel.map(|v| v * 16), self.corners[i]))
    }

    /// As covers in ps2_gs_draw.comp, for a pixel in the bounds.
    fn covers(&self, pixel: Point) -> bool {
        (0..3).all(|i| {
            let [x, y] = self.edges[i];
            let side = self.side(i, pixel);
            side > 0 || side == 0 && (y < 0 || y == 0 && x > 0)
        })
    }

    /// As reaches in ps2_gs_bin.comp, for a box in the bounds.
    fn reaches(&self, i: usize, [low, high]: [Point; 2]) -> bool {
        let [x, y] = self.edges[i];
        let best = [
            if y < 0 { high[0] } else { low[0] },
            if x > 0 { high[1] } else { low[1] },
        ];
        self.side(i, best) >= 0
    }
}

/// A coordinate range at or near the limits, and three values in it. Of the
/// ranges that start at `low`, `most` is the longest.
fn axis(next: &mut impl FnMut() -> u64, most: u64) -> [i32; 3] {
    let mut pick = |n: u64| ((next() >> 8) % n) as i32;
    let extent = match pick(4) {
        0 => most as i32,
        1 => most as i32 - pick(3),
        2 => 16 * (1 + pick(64)),
        _ => 1 + pick(most),
    };
    // Most ranges must meet the pixels from 0 to 2047.
    let low = match pick(4) {
        0 => 32767 - extent,
        1 => -pick(extent as u64 + 1),
        2 => (pick(32768) - extent / 2).min(32767 - extent),
        _ => pick(32768 - extent.min(32767) as u64),
    };
    let low = low.max(-32768);
    [(); 3].map(|()| match pick(4) {
        0 => low,
        1 => low + extent,
        2 => low + (pick(extent as u64 + 1) & !15),
        _ => low + pick(extent as u64 + 1),
    })
}

fn triangle(next: &mut impl FnMut() -> u64, most: u64) -> [Vertex; 3] {
    let (x, y) = (axis(next, most), axis(next, most));
    core::array::from_fn(|i| Vertex {
        x: x[i],
        y: y[i],
        ..Vertex::default()
    })
}

/// The first and last pixel that the bounds of a triangle leave on a screen.
fn bounds(vertices: [Vertex; 3], size: Point) -> Option<[Point; 2]> {
    let axis = |i: usize, at: fn(Vertex) -> i32| {
        let [a, b, c] = vertices.map(at);
        let first = ((a.min(b).min(c) + 15) >> 4).max(0);
        let last = (((a.max(b).max(c) + 15) >> 4) - 1).min(size[i] - 1);
        (first <= last).then_some([first, last])
    };
    let (x, y) = (axis(0, |v| v.x)?, axis(1, |v| v.y)?);
    Some([[x[0], y[0]], [x[1], y[1]]])
}

/// A pixel in the bounds, most often next to an edge.
fn pixel(next: &mut impl FnMut() -> u64, vertices: [Vertex; 3], [low, high]: [Point; 2]) -> Point {
    let mut pick = |n: i32| ((next() >> 8) % n as u64) as i32;
    if pick(4) == 0 {
        return [0, 1].map(|i| low[i] + pick(high[i] - low[i] + 1));
    }
    let i = pick(3) as usize;
    let (a, b) = (vertices[i], vertices[(i + 1) % 3]);
    let share = f64::from(pick(1 << 20)) / f64::from(1 << 20);
    let at = |a: i32, b: i32| (f64::from(a) + share * f64::from(b - a)) as i32 >> 4;
    let p = [at(a.x, b.x) + pick(3) - 1, at(a.y, b.y) + pick(3) - 1];
    [0, 1].map(|i| p[i].clamp(low[i], high[i]))
}

#[test]
fn near_triangles_cover_the_pixels_of_the_software_edges() {
    let mut next = random(0xa54f_f53a_5f1d_36f1);
    let mut counts = [0; 4];
    for i in 0..40_000 {
        let vertices = triangle(&mut next, 32767);
        let at = vertices.map(|v| [v.x, v.y]);
        assert!(near(&vertices), "{at:?}");
        let [a, b, c] = vertices;
        let area = edge(a, b, c.x, c.y);
        let t = Triangle::new(vertices);
        // The kernel splits divisions by a doubled area below 2^30.
        assert!(i64::from(t.area) == area.abs() && t.area < 1 << 30);
        let Some([first, last]) = bounds(vertices, [2048; 2]) else {
            continue;
        };
        let covered =
            |[x, y]: Point| area != 0 && triangle_span(vertices, area, x..x + 1, y).contains(&x);
        let p = pixel(&mut next, vertices, [first, last]);
        assert_eq!(t.covers(p), covered(p), "{at:?} at {p:?}");
        counts[usize::from(covered(p))] += 1;
        if i % 8 != 0 {
            continue;
        }
        // Tiles start at any row, but at multiples of 16 columns.
        let top = p[1] - ((next() >> 8) % 16) as i32;
        let low = [(p[0] & !15).max(first[0]), top.max(first[1])];
        let high = [(p[0] | 15).min(last[0]), (top + 15).min(last[1])];
        let pixels = || (low[1]..=high[1]).flat_map(|y| (low[0]..=high[0]).map(move |x| [x, y]));
        for i in 0..3 {
            let any = pixels().any(|p| t.side(i, p) >= 0);
            assert_eq!(t.reaches(i, [low, high]), any, "edge {i} of {at:?}");
        }
        let reached = (0..3).all(|i| t.reaches(i, [low, high]));
        assert!(reached || !pixels().any(covered), "{at:?} at {low:?}");
        counts[2 + usize::from(reached)] += 1;
    }
    assert!(counts.iter().all(|&n| n > 500), "{counts:?}");
}

#[test]
fn one_step_past_a_limit_a_triangle_is_not_near() {
    let at = |x: [i32; 3], y: [i32; 3]| {
        near(&core::array::from_fn::<_, 3, _>(|i| Vertex {
            x: x[i],
            y: y[i],
            ..Vertex::default()
        }))
    };
    for (values, holds) in [
        ([-32768, -1, -5], true),
        ([-32769, -2, -5], false),
        ([32767, 0, 9], true),
        ([32768, 1, 9], false),
        ([-32768, 0, 0], false),
        ([32767, -1, 9], false),
        ([5, -100, 32667], true),
        ([5, -100, 32668], false),
    ] {
        assert_eq!(at(values, [0, 16, 32]), holds, "{values:?} in X");
        assert_eq!(at([0, 16, 32], values), holds, "{values:?} in Y");
    }
}

/// Triangles on both sides of the limits, each through a small window on one
/// of its edges, on a wide and on a tall target.
#[test]
fn devices_match_scalar_for_triangles_at_the_limits_of_near() {
    for (name, backend, _) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        let mut next = random(0x510e_527f_ade6_82d1);
        for (width, size) in [(32, [2048, 256]), (4, [256, 2048])] {
            let mut counts = [0; 2];
            for gs in [&mut gpu, &mut cpu] {
                gs.reg(0x4c, width << 16);
                gs.reg(0x4e, 256);
                gs.reg(0x47, 0x50000);
            }
            for _ in 0..3000 {
                let most = [32767, 32769, 65535][(next() >> 8) as usize % 3];
                let vertices = triangle(&mut next, most);
                let Some(area) = bounds(vertices, size) else {
                    continue;
                };
                let window = pixel(&mut next, vertices, area);
                let [(left, right), (top, bottom)] = core::array::from_fn(|i| {
                    let first = (window[i] - ((next() >> 8) % 12) as i32).max(0);
                    (first as u64, (window[i] + 4).min(size[i] - 1) as u64)
                });
                let offset = [vertices.map(|v| v.x), vertices.map(|v| v.y)]
                    .map(|v| v.into_iter().min().unwrap().min(0).unsigned_abs());
                let corners = vertices.map(|v| {
                    let at = [v.x, v.y];
                    let [x, y] = [0, 1].map(|i| (at[i] + offset[i] as i32) as u64);
                    // A sum past 16 bits would move the corner.
                    (x < 65536 && y < 65536).then(|| [next(), x | y << 16 | next() << 32])
                });
                let [Some(a), Some(b), Some(c)] = corners else {
                    continue;
                };
                counts[usize::from(near(&vertices))] += 1;
                for gs in [&mut gpu, &mut cpu] {
                    gs.reg(0x18, u64::from(offset[0]) | u64::from(offset[1]) << 32);
                    gs.reg(0x40, left | right << 16 | top << 32 | bottom << 48);
                    gs.reg(0, 3 | 8);
                    for [color, position] in [a, b, c] {
                        gs.reg(1, color & 0xffff_ffff);
                        gs.reg(5, position);
                    }
                }
            }
            assert!(counts.iter().all(|&n| n > 500), "{counts:?}");
            // The kernels use 32 bits where a record says so.
            let records = gpu.raster.as_ref().unwrap().batch.records();
            let marked = records.iter().filter(|r| r[4] >> 21 & 1 != 0).count();
            assert_eq!([records.len() - marked, marked], counts);
            assert!(gpu.debug_vram() == cpu.debug_vram(), "{width} on {name}");
        }
        assert!(gpu.has_backend(), "{name}");
    }
}
