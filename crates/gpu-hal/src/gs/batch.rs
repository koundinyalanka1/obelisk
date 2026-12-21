//! Ordered draws for a single, non-aliasing 32/24-bit framebuffer.
//! Keep the commands until a guest read, transfer or state capture needs
//! CPU pixels. A replacement context can rebuild VRAM without the old GPU.
#[cfg(any(feature = "vulkan", target_os = "ios", test))]
use super::Reference;
use super::{Raster, Surface, Vertex};

const CAPACITY: usize = 4096;
const HEADER: usize = (4 << 20) + 24;
const RECORDS: usize = HEADER + 16;
const RECORD_BYTES: usize = 64;
// One bit per primitive, one bin per 16x16 tile in the GS coordinate range.
pub const GS_BUFFER_SIZE: usize = RECORDS + CAPACITY * RECORD_BYTES + 128 * 128 * (CAPACITY / 8);

// GS pages wrap every four MiB. Include both ends of a wrapped
// surface. A range may conservatively include untouched columns.
#[derive(Default, Clone, Copy)]
struct Pages([u64; 8]);
impl Pages {
    fn span(start: usize, end: usize) -> Self {
        let mut bits = Self::default();
        for page in start..end.min(start + 512) {
            bits.0[page / 64 % 8] |= 1u64 << (page % 64);
        }
        bits
    }
    fn intersects(self, other: Self) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }
    fn insert(&mut self, other: Self) {
        for (dest, bits) in self.0.iter_mut().zip(other.0) {
            *dest |= bits;
        }
    }
}

#[derive(Default)]
pub(super) struct Batch {
    records: Vec<[u32; 16]>,
    base: u64,
    color: Pages,
    depth: Pages,
    texture: Pages,
    zbase: Option<u32>,
}
impl Batch {
    pub fn clear(&mut self) {
        self.base = self.base.wrapping_add(self.records.len() as u64);
        self.records.clear();
        self.color = Pages::default();
        self.depth = Pages::default();
        self.texture = Pages::default();
        self.zbase = None;
    }
}

#[cfg(any(feature = "vulkan", target_os = "ios", test))]
#[derive(Default)]
pub(crate) struct Submission {
    completed: u64,
    staged: u64,
    pub grid: [u32; 2],
}
#[cfg(any(feature = "vulkan", target_os = "ios", test))]
impl Submission {
    pub fn commit(&mut self) {
        self.completed = self.staged;
        self.grid = [0; 2];
    }

    pub fn stage(&mut self, gs: &mut Reference, full: bool, mut copy: impl FnMut(usize, &[u8])) {
        gs.stage(full, &mut copy);
        let batch = &gs.raster.as_ref().unwrap().batch;
        let first = if full {
            0
        } else {
            self.completed.saturating_sub(batch.base) as usize
        };
        self.staged = batch.base.wrapping_add(batch.records.len() as u64);
        self.grid = [0; 2];
        let records = &batch.records[first.min(batch.records.len())..];
        if records.is_empty() {
            return;
        }
        let mut lo = [2048; 2];
        let mut hi = [0; 2];
        let bytes = |word: &[u32; 16]| {
            let mut bytes = [0; 64];
            for (dst, w) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(word) {
                *dst = w.to_le_bytes();
            }
            bytes
        };
        for (i, record) in records.iter().enumerate() {
            for axis in 0..2 {
                let shift = 16 * axis;
                lo[axis] = lo[axis].min((record[0] >> shift) & 65535);
                hi[axis] = hi[axis].max((record[1] >> shift) & 65535);
            }
            copy(RECORDS + RECORD_BYTES * i, &bytes(record));
        }
        self.grid = core::array::from_fn(|i| (hi[i] - lo[i]).div_ceil(16));
        let header = [records.len() as u32, lo[0], lo[1], self.grid[0]];
        let mut packed = [0; 16];
        for (dst, v) in packed.as_chunks_mut::<4>().0.iter_mut().zip(header) {
            *dst = v.to_le_bytes();
        }
        copy(HEADER, &packed);
    }
}

impl Raster {
    /// PSMCT32 copies with an in-bounds, increasing texture footprint.
    /// Word 15 selects integer texel strides (0), fixed-point nearest (1)
    /// or fixed-point bilinear (2). Scaled copies retain the full UV delta
    /// so clipped draws can divide once using the original sprite extent.
    pub(super) fn sprite_copy(&self, a: Vertex, b: Vertex) -> Option<[u32; 5]> {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let frame = self.regs[0x4c + ctx];
        let test = self.regs[0x47 + ctx];
        let tex = self.regs[6 + ctx];
        let src = Surface::texture(tex);
        if prim & (7 | 16 | 32 | 128 | 256) != 6 | 16 | 256
            || (a.x | a.y | b.x | b.y) & 15 != 0
            || !matches!(Surface::frame(frame).format, 0 | 1 | 2 | 10)
            || src.format != 0
            || src.base & 31 != 0
            || self.regs[0x22] & 2 != 0
            || test & 0x4000 != 0
            || test & 1 != 0 && test & 15 != 3
            || test & 65536 != 0 && (test >> 17 & 3 != 1 || self.regs[0x4e + ctx] >> 32 & 1 == 0)
        {
            return None;
        }
        let mask = match tex >> 34 & 7 {
            0 if b.rgba & 0xffffff == 0x808080 => 0xffffff,
            1 if b.rgba == 0x80808080 => u32::MAX,
            2 => 0xffffff,
            3 => u32::MAX,
            _ => return None,
        };
        let linear = self.regs[0x14 + ctx] & 32 != 0;
        let mut scaled = false;
        let mut origin = 0;
        let mut stride = 0;
        let mut fixed = 0;
        let mut extent = 0;
        for (i, span) in [b.x - a.x, b.y - a.y].into_iter().enumerate() {
            let start = i32::from(a.uv[i]) - if linear { 8 } else { 0 };
            let delta = i32::from(b.uv[i]) - i32::from(a.uv[i]);
            if span <= 0 || start < 0 || delta < 0 {
                return None;
            }
            scaled |= delta % span != 0 || linear && start & 15 != 0;
            let pixels = span / 16;
            let last = start + (pixels - 1) * delta / pixels;
            let end = (last + if linear { 15 } else { 0 }) >> 4;
            let clamp = self.regs[8 + ctx];
            let (min, max) = match clamp >> (2 * i) & 3 {
                0 | 1 => (0, (1 << (tex >> (26 + 4 * i) & 15)) - 1),
                2 => (
                    (clamp >> (4 + 20 * i)) as i32 & 1023,
                    (clamp >> (14 + 20 * i)) as i32 & 1023,
                ),
                _ => return None,
            };
            if start >> 4 < min || end > max {
                return None;
            }
            if i == 0 && end as usize >= src.width * 64
                || i == 1 && src.base / 32 + (end as usize / 32 + 1) * src.width > 512
            {
                return None;
            }
            origin |= (start as u32 >> 4) << (16 * i);
            stride |= ((delta / span) as u32) << (16 * i);
            fixed |= (start as u32) << (16 * i);
            extent |= (delta as u32) << (16 * i);
        }
        if scaled {
            Some([tex as u32, fixed, extent, mask, 1 + u32::from(linear)])
        } else {
            Some([tex as u32, origin, stride, mask, 0])
        }
    }

    /// Enable the bounded GPU command stream. Allocation failure leaves
    /// the CPU renderer usable with the existing scanout backend.
    pub fn enable_compute(&mut self) {
        if self.batch.records.capacity() == 0 {
            let _ = self.batch.records.try_reserve_exact(CAPACITY);
        }
    }

    pub(super) fn defer(&mut self, kind: u64, v: [Vertex; 3]) -> bool {
        if self.batch.records.capacity() == 0 || !matches!(kind, 0 | 3..=6) {
            return false;
        }
        let prim = self.prim();
        let ctx = ((prim >> 9) & 1) as usize;
        let frame = self.regs[0x4c + ctx];
        let fb = Surface::frame(frame);
        let test = self.regs[0x47 + ctx] as u32;
        let zbuf = self.regs[0x4e + ctx];
        // Other draws and texture feedback are resolved in guest order
        // through the scalar pixel pipeline. Never read a stale CPU page.
        let depth = test & 65536 != 0 && (test >> 17 & 3 != 1 || zbuf >> 32 & 1 == 0);
        let gouraud =
            prim & 8 != 0 && matches!(kind, 3..=5) && v.iter().any(|p| p.rgba != v[2].rgba);
        if prim & (32 | 128) != 0
            || fb.format > 1
            || fb.width == 0
            || depth
                && (zbuf >> 24 & 15 > 1 || matches!(kind, 3..=5) && v.iter().any(|p| p.z != v[2].z))
        {
            return false;
        }
        let copy = if prim & 16 != 0 {
            let Some(copy) = self.sprite_copy(v[0], v[1]) else {
                return false;
            };
            Some(copy)
        } else {
            None
        };
        let last = match kind {
            0 => 0,
            6 => 1,
            _ => 2,
        };
        let verts = &v[..=last];
        if verts
            .iter()
            .any(|p| !(0..=32767).contains(&p.x) || !(0..=32767).contains(&p.y))
        {
            return false;
        }
        // Integer barycentrics match the f64 reference exactly for a
        // power-of-two area. Limit the largest channel numerator to u32.
        if gouraud {
            let area = super::draw::edge(v[0], v[1], v[2].x, v[2].y).unsigned_abs();
            if !area.is_power_of_two() || area > 1 << 24 {
                return false;
            }
        }
        let sc = self.regs[0x40 + ctx];
        let bounds = |f: fn(&Vertex) -> i32, clip: u64| {
            let min = verts.iter().map(f).min().unwrap() as u32;
            let max = verts.iter().map(f).max().unwrap() as u32;
            let (start, end) = if last == 0 {
                (min / 16, min / 16 + 1)
            } else {
                (min.div_ceil(16), max.div_ceil(16))
            };
            (
                start.max(clip as u32 & 2047),
                end.min((clip as u32 >> 16 & 2047) + 1),
            )
        };
        let (x0, x1) = bounds(|p| p.x, sc);
        let (y0, y1) = bounds(|p| p.y, sc >> 32);
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        // Independent invocations must never alias through pitch or wrap.
        if x1 as usize > fb.width * 64 || y1.div_ceil(32) as usize * fb.width > 512 {
            return false;
        }
        let records = &self.batch.records;
        if records.len() == CAPACITY || records.first().is_some_and(|r| r[2] != frame as u32) {
            self.checkpoint();
        }
        let pages = |base: usize| {
            Pages::span(
                base + y0 as usize / 32 * fb.width,
                base + y1.div_ceil(32) as usize * fb.width,
            )
        };
        let color = pages(fb.base / 32);
        let zbase = zbuf as u32 & 511;
        let z = if depth {
            pages(zbase as usize)
        } else {
            Pages::default()
        };
        let texture = copy.map_or_else(Pages::default, |r| {
            let src = Surface::texture(r[0] as u64);
            let offset = y1 - 1 - v[0].y as u32 / 16;
            let advance = offset * (r[2] >> 16);
            let last_row = if r[4] == 0 {
                (r[1] >> 16) + advance
            } else {
                // A fractional bottom sample may cross into the next page.
                let rows = (v[1].y - v[0].y) as u32 / 16;
                ((r[1] >> 16) + advance / rows + if r[4] == 2 { 15 } else { 0 }) >> 4
            };
            let end = src.base / 32 + (last_row as usize / 32 + 1) * src.width;
            Pages::span(src.base / 32, end)
        });
        // A different Z mapping can send two screen coordinates to one
        // address. Reject that case and both directions of texture feedback.
        if color.intersects(z) || texture.intersects(color) || texture.intersects(z) {
            return false;
        }
        let batch = &mut self.batch;
        if depth && batch.zbase.is_some_and(|base| base != zbase)
            || color.intersects(batch.depth)
            || z.intersects(batch.color)
            || texture.intersects(batch.color)
            || texture.intersects(batch.depth)
            || batch.texture.intersects(color)
            || batch.texture.intersects(z)
        {
            self.checkpoint();
        }
        self.batch.color.insert(color);
        self.batch.depth.insert(z);
        self.batch.texture.insert(texture);
        if depth {
            self.batch.zbase = Some(zbase);
        }
        let alpha = self.regs[0x42 + ctx];
        let flags = (prim as u32 & 2047 & !8)
            | (u32::from(gouraud) << 3)
            | (u32::from(depth) << 16)
            | ((self.regs[0x22] as u32 & 3) << 11)
            | ((self.regs[0x4a + ctx] as u32 & 1) << 13)
            | ((self.regs[0x49] as u32 & 1) << 14)
            | ((self.regs[0x46] as u32 & 1) << 15);
        let mut record = [
            x0 | y0 << 16,
            x1 | y1 << 16,
            frame as u32,
            (frame >> 32) as u32,
            flags,
            v[last].rgba,
            alpha as u32,
            (alpha >> 32) as u32,
            test,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        for (xy, p) in record[9..].iter_mut().zip(verts) {
            *xy = p.x as u32 | (p.y as u32) << 16;
        }
        if let Some(copy) = copy {
            record[11..16].copy_from_slice(&copy);
        } else {
            record[12] = v[0].rgba;
            record[13] = v[1].rgba;
            record[14] = v[last].z;
            record[15] = zbase | ((zbuf >> 24 & 1) as u32) << 9 | ((zbuf >> 32 & 1) as u32) << 10;
        }
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.queued += 1;
        }
        self.batch.records.push(record);
        true
    }

    /// Reconstruct the CPU mirror through the same primitive code as the
    /// software backend. Replay never changes the guest's vertex assembly.
    pub fn checkpoint(&mut self) {
        if self.batch.records.is_empty() {
            return;
        }
        let registers = self.regs;
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.replayed += self.batch.records.len() as u64;
        }
        let mut batch = core::mem::take(&mut self.batch);
        for r in &batch.records {
            let flags = r[4];
            let prim = flags as u64 & 2047;
            let ctx = (prim >> 9) as usize & 1;
            self.regs[0] = prim;
            self.regs[0x1a] = 1;
            self.regs[0x22] = (flags as u64 >> 11) & 3;
            self.regs[0x4a + ctx] = (flags as u64 >> 13) & 1;
            self.regs[0x49] = (flags as u64 >> 14) & 1;
            self.regs[0x46] = (flags as u64 >> 15) & 1;
            let end = r[1] - 0x10001;
            self.regs[0x40 + ctx] = (r[0] & 65535) as u64
                | ((end & 65535) as u64) << 16
                | ((r[0] >> 16) as u64) << 32
                | ((end >> 16) as u64) << 48;
            self.regs[0x4c + ctx] = r[2] as u64 | (r[3] as u64) << 32;
            self.regs[0x42 + ctx] = r[6] as u64 | (r[7] as u64) << 32;
            self.regs[0x47 + ctx] = r[8] as u64;
            self.regs[0x4e + ctx] = if flags & 65536 != 0 {
                u64::from(r[15] & 511)
                    | (u64::from(r[15] >> 9 & 1) << 24)
                    | (u64::from(r[15] >> 10 & 1) << 32)
            } else {
                1 << 32
            };
            let v = core::array::from_fn(|n| Vertex {
                x: (r[9 + n] & 65535) as i32,
                y: (r[9 + n] >> 16) as i32,
                rgba: if prim & 8 != 0 && n < 2 {
                    r[12 + n]
                } else {
                    r[5]
                },
                z: r[14],
                ..Vertex::default()
            });
            if prim & 16 != 0 {
                let range =
                    |shift: u32| ((r[0] >> shift) & 65535) as i32..((r[1] >> shift) & 65535) as i32;
                self.copy_sprite(
                    Surface::frame(self.regs[0x4c + ctx]),
                    v[0],
                    v[1],
                    range(0),
                    range(16),
                    r[11..16].try_into().unwrap(),
                );
            } else {
                self.primitive(prim & 7, v);
            }
        }
        self.regs = registers;
        batch.clear();
        self.batch = batch;
    }
}
