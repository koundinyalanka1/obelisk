use super::{Raster, Surface, Vertex, channel, channels, expand};

fn edge(a: Vertex, b: Vertex, x: i32, y: i32) -> i64 {
    (b.x - a.x) as i64 * (y - a.y) as i64 - (b.y - a.y) as i64 * (x - a.x) as i64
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

impl Raster {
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
        if !kick || self.defer(kind, [a, b, c]) {
            return;
        }
        self.checkpoint();
        self.primitive(kind, [a, b, c]);
    }
    pub(super) fn primitive(&mut self, kind: u64, [a, b, c]: [Vertex; 3]) {
        match kind {
            0 => self.pixel(a.x >> 4, a.y >> 4, a),
            1 | 2 => {
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let n = ((dx.abs().max(dy.abs()) + 15) / 16).max(1);
                for i in 0..n {
                    let p = self.interpolate([a, b, b], i as f64 / n as f64, 0.);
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
                if xs.len() * ys.len() >= 8192 && std::env::var_os("OBELISK_PS2_DRAWS").is_some() {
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
                // A solid sprite needs no texture interpolation or destination
                // read. Keep the normal swizzle and dirty tracking, including
                // the shared high byte of PSMCT24 and VRAM wraparound.
                if kind == 6 && prim & (16 | 32 | 64) == 0 && self.regs[0x22] & 2 == 0 {
                    let frame = self.regs[0x4c + ctx];
                    let fb = Surface::frame(frame);
                    let test = self.regs[0x47 + ctx];
                    let z_pass = test & 65536 == 0
                        || test >> 17 & 3 == 1 && self.regs[0x4e + ctx] >> 32 & 1 != 0;
                    if frame >> 32 == 0 && fb.format <= 1 && test & 0x4001 == 0 && z_pass {
                        let color = b.rgba | ((self.regs[0x4a + ctx] as u32 & 1) << 31);
                        for y in ys {
                            for x in xs.clone() {
                                self.raw_write(fb, x as usize, y as usize, color);
                            }
                        }
                        return;
                    }
                }
                for y in ys {
                    for x in xs.clone() {
                        let p = if kind == 6 {
                            let mut p = b;
                            if prim & 16 == 0 {
                                self.pixel(x, y, p);
                                continue;
                            }
                            for (i, dx, len) in
                                [(0, x * 16 - a.x, b.x - a.x), (1, y * 16 - a.y, b.y - a.y)]
                            {
                                let t = dx as f64 / len as f64;
                                if prim & 256 != 0 {
                                    p.uv[i] = (a.uv[i] as f64
                                        + (b.uv[i] as f64 - a.uv[i] as f64) * t)
                                        as u16;
                                } else {
                                    let u = f32::from_bits(a.stq[i]);
                                    p.stq[i] =
                                        (u + (f32::from_bits(b.stq[i]) - u) * t as f32).to_bits()
                                }
                            }
                            p
                        } else {
                            let edges = [(b, c), (c, a), (a, b)];
                            let mut edges_at_pixel = [0; 3];
                            let mut inside = true;
                            for (i, (u, v)) in edges.into_iter().enumerate() {
                                let e = edge(u, v, x * 16, y * 16);
                                let (u, v) = if area < 0 { (v, u) } else { (u, v) };
                                if e * area.signum() < 0
                                    || e == 0 && (v.y > u.y || v.y == u.y && v.x < u.x)
                                {
                                    inside = false;
                                    break;
                                }
                                edges_at_pixel[i] = e;
                            }
                            if !inside {
                                continue;
                            }
                            self.interpolate(
                                [a, b, c],
                                edges_at_pixel[1] as f64 / area as f64,
                                edges_at_pixel[2] as f64 / area as f64,
                            )
                        };
                        self.pixel(x, y, p)
                    }
                }
            }
            _ => (),
        }
    }
    fn interpolate(&self, v: [Vertex; 3], wb: f64, wc: f64) -> Vertex {
        // Interpolate differences so constant alpha and depth stay exact.
        // Independently rounded weights can otherwise sum to just under 1,
        // losing a unit on truncation and failing an equality test.
        let f = |get: &dyn Fn(Vertex) -> f64| {
            let base = get(v[0]);
            base + wb * (get(v[1]) - base) + wc * (get(v[2]) - base)
        };
        let mut p = v[2];
        let prim = self.prim();
        if self.regs[0x47 + (prim as usize >> 9 & 1)] & 65536 != 0 {
            p.z = f(&|v| v.z as f64) as u32;
        }
        if prim & 32 != 0 {
            p.fog = f(&|v| v.fog as f64) as u8;
        }
        if prim & 8 != 0 && (v[0].rgba != p.rgba || v[1].rgba != p.rgba) {
            p.rgba = channels(|l| f(&|v| channel(v.rgba, l) as f64) as u32)
        }
        if prim & 16 != 0 {
            if prim & 256 != 0 {
                p.uv = core::array::from_fn(|i| f(&|v| v.uv[i] as f64) as u16);
            } else {
                p.stq = core::array::from_fn(|i| {
                    (f(&|v| f32::from_bits(v.stq[i]) as f64) as f32).to_bits()
                });
            }
        }
        p
    }
    fn texture(&self, ctx: usize, p: Vertex) -> u32 {
        let tex = self.regs[6 + ctx];
        let surface = Surface::texture(tex);
        let clamp = self.regs[8 + ctx];
        let linear = self.regs[0x14 + ctx] & 32 != 0;
        let size = |i: usize| 1i32 << ((tex >> (26 + 4 * i)) & 15);
        let mut uv = [0; 2];
        for (i, u) in uv.iter_mut().enumerate() {
            let fixed = if self.prim() & 256 != 0 {
                p.uv[i] as i32
            } else {
                (f32::from_bits(p.stq[i]) * (size(i) * 16) as f32 / f32::from_bits(p.stq[2])) as i32
            };
            *u = fixed.saturating_sub(if linear { 8 } else { 0 });
        }
        let coord = |i: usize, offset: i32| {
            let u = (uv[i] >> 4) + offset;
            let size = size(i);
            let lo = (clamp >> (4 + i * 20)) as i32 & 1023;
            let hi = (clamp >> (14 + i * 20)) as i32 & 1023;
            (match (clamp >> (i * 2)) & 3 {
                0 => u & (size - 1),
                1 => u.clamp(0, size - 1),
                2 => u.max(lo).min(hi),
                _ => (u & lo) | hi,
            }) as usize
        };
        // Expand each palette sample before interpolation.
        let x = coord(0, 0);
        let y = coord(1, 0);
        let color = if linear && (uv[0] | uv[1]) & 15 != 0 {
            let right = coord(0, 1);
            let bottom = coord(1, 1);
            let [u, v] = uv.map(|n| n as u32 & 15);
            let taps = [(x, y), (right, y), (x, bottom), (right, bottom)];
            let colors = if tex >> 51 & 1023 == 0 && matches!(surface.format, 19 | 20) {
                // CSM1, 32-bit palette, CSA=0. Resolve the palette from
                // live VRAM so uploads and framebuffer aliases stay visible.
                let palette = Surface {
                    base: (tex >> 37) as usize & 16383,
                    width: 1,
                    format: 0,
                };
                let indexed = |format| {
                    taps.map(|(x, y)| {
                        let index = self.raw_read(Surface { format, ..surface }, x, y) as usize;
                        let col = (index & 7) | (index >> 1 & 8);
                        let row = (index >> 4 & 14) | (index >> 3 & 1);
                        self.raw_read(palette, col, row)
                    })
                };
                if surface.format == 19 {
                    indexed(19)
                } else {
                    indexed(20)
                }
            } else {
                taps.map(|(x, y)| self.texel(tex, surface, x, y))
            };
            bilinear(colors, u, v)
        } else {
            self.texel(tex, surface, x, y)
        };
        if tex >> 34 & 7 == 3 {
            return color;
        }
        channels(|l| {
            let (v, t) = (channel(p.rgba, l), channel(color, l));
            if l == 3 && tex & (1 << 34) == 0 {
                return v;
            }
            match (tex >> 35 & 3, l) {
                (0, _) => (v * t / 128).min(255),
                (1, _) | (3, 3) => t,
                (2, 3) => (v + t).min(255),
                _ => (v * t / 128 + (p.rgba >> 24)).min(255),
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
        let frame = self.regs[0x4c + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let fb = Surface::frame(frame);
        let zb = Surface {
            base: (zbuf as usize & 511) * 32,
            width: fb.width,
            format: 0x30 | ((zbuf >> 24) as u8 & 15),
        };
        // These tests depend only on the destination. Reject covered
        // fragments before doing up to eight texture and palette reads.
        let test = self.regs[0x47 + ctx];
        if test & 65536 != 0 {
            match test >> 17 & 3 {
                0 => return,
                2 if p.z < self.raw_read(zb, x, y) => return,
                3 if p.z <= self.raw_read(zb, x, y) => return,
                _ => (),
            }
        }
        let old = self.raw_read(fb, x, y);
        let dst = expand(old, fb);
        if test & 0x4000 != 0 && fb.bits() != 24 && (dst >> 31) != ((test >> 15) as u32 & 1) {
            return;
        }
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
        let mut mask = (frame >> 32) as u32;
        let mut write_z = test & 65536 != 0 && zbuf >> 32 & 1 == 0;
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
            self.raw_write(zb, x, y, p.z)
        }
        if mask == u32::MAX {
            return;
        }
        if prim & 64 != 0 && (self.regs[0x49] & 1 == 0 || src >> 31 != 0) {
            let alpha = self.regs[0x42 + ctx];
            let factor = match alpha >> 4 & 3 {
                0 => src >> 24,
                1 => dst >> 24,
                _ => (alpha >> 32) as u8 as u32,
            };
            src = channels(|l| {
                if l == 3 {
                    return src >> 24;
                }
                let get = |n: u32| match alpha >> n & 3 {
                    0 => channel(src, l) as i32,
                    1 => channel(dst, l) as i32,
                    _ => 0,
                };
                let v = (((get(0) - get(2)) * factor as i32) >> 7) + get(6);
                if self.regs[0x46] & 1 != 0 {
                    v.clamp(0, 255) as u32
                } else {
                    v as u32
                }
            })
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
            let pack =
                |v: u32| (v >> 3) & 31 | (v >> 6) & 992 | (v >> 9) & 31744 | (v >> 16) & 32768;
            src = pack(src);
            mask = pack(mask)
        }
        self.raw_write(fb, x, y, src & !mask | old & mask)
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
