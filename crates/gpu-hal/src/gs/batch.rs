//! Ordered draws for a single, non-aliasing framebuffer.
//! Keep the commands until a guest read, transfer or state capture needs
//! CPU pixels. A replacement context can rebuild VRAM without the old GPU.
#[cfg(any(feature = "vulkan", target_os = "ios", test))]
use super::Reference;
use super::{Raster, Surface, Vertex};

const CAPACITY: usize = 4096;
const HEADER: usize = (4 << 20) + 24;
// Each pass supplies first record, count, packed origin and packed grid.
const PASSES: usize = 32;
const RECORDS: usize = HEADER + 8 + PASSES * 16;
const WORDS: usize = 42;
pub(super) const RECORD_BYTES: usize = WORDS * 4;
const PAGE: usize = 8192;
const HISTORY: usize = 256;
const MAPS: usize = RECORDS + CAPACITY * RECORD_BYTES;
const SAVED: usize = MAPS + HISTORY * 512 * 4;
const BINS: usize = SAVED + HISTORY * PAGE;
// One bit per primitive, one bin per 16x16 tile in the GS coordinate range.
pub const GS_BUFFER_SIZE: usize = BINS + 128 * 128 * (CAPACITY / 8);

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
    fn rect(s: Surface, x: usize, y: usize, right: usize, bottom: usize) -> Self {
        let (w, h) = match s.format {
            19 => (128, 64),
            20 => (128, 128),
            _ if s.bits() == 16 => (64, 64),
            _ => (64, 32),
        };
        let pitch = (s.width * 64 / w).max(1);
        let base = s.base / 32;
        Self::span(
            base + y / h * pitch + x / w,
            base + bottom / h * pitch + right / w + 1 + usize::from(s.base & 31 != 0),
        )
    }
    fn texture(tex: u64, clamp: u64, clut: u64) -> Option<(Self, Self)> {
        let src = Surface::texture(tex);
        let max = |i: usize| match clamp >> (2 * i) & 3 {
            0 | 1 => (1 << (tex >> (26 + 4 * i) & 15)) - 1,
            2 => (clamp >> (14 + 20 * i)) as usize & 1023,
            _ => ((clamp >> (4 + 20 * i)) | (clamp >> (14 + 20 * i))) as usize & 1023,
        };
        let pages = Self::rect(src, 0, 0, max(0), max(1));
        let mut palette_pages = Self::default();
        if src.bits() <= 8 {
            let window = tex >> 55 & 1 != 0;
            let palette = Surface {
                base: (tex >> 37) as usize & 16383,
                width: if window { clut as usize & 63 } else { 1 },
                format: (tex >> 51) as u8 & 15,
            };
            if !matches!(palette.format, 0 | 1 | 2 | 10) {
                return None;
            }
            let start = (tex >> 56) as usize % 32 * 16;
            let end = start + (1 << src.bits()) - 1;
            palette_pages.insert(if window {
                let x = (clut >> 6) as usize % 64 * 16;
                let y = (clut >> 12) as usize % 1024;
                Self::rect(palette, x + start, y, x + end, y)
            } else {
                // CSM1 permutes bits 3 and 4, within groups of 32 entries.
                Self::rect(palette, 0, (start & !31) / 16, 15, (end | 31) / 16)
            });
        }
        Some((pages, palette_pages))
    }
    fn count(self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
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
    records: Vec<[u32; WORDS]>,
    // Each overwrite freezes just the sampled pages that would be lost.
    // The boundary is the first record that sees the replacement data.
    versions: Vec<(usize, usize)>,
    saved: Vec<u8>,
    live: Pages,
    high: Pages,
    pub(super) transfer_checked: bool,
    #[cfg(feature = "ps2-metrics")]
    pub(super) samples: u64,
    base: u64,
    starts: [usize; PASSES],
    pass: usize,
    targets: Pages,
    color: Pages,
    depth: Pages,
    texture: Pages,
    zbase: Option<u32>,
}
impl Batch {
    #[cfg(feature = "ps2-metrics")]
    pub(super) fn pending(&self) -> u64 {
        self.records.len() as u64
    }
    pub fn clear(&mut self) {
        #[cfg(feature = "ps2-metrics")]
        {
            self.samples = 0;
        }
        self.base = self.base.wrapping_add(self.records.len() as u64);
        self.records.clear();
        self.versions.clear();
        self.saved.clear();
        self.live = Pages::default();
        self.high = Pages::default();
        self.targets = Pages::default();
        self.pass = 0;
        self.transfer_checked = false;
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
    pub passes: [[u32; 4]; PASSES],
    pub count: usize,
}
#[cfg(any(feature = "vulkan", target_os = "ios", test))]
impl Submission {
    pub fn commit(&mut self) {
        self.completed = self.staged;
        self.grid = [0; 2];
        self.count = 0;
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
        self.count = 0;
        let records = &batch.records[first.min(batch.records.len())..];
        if records.is_empty() {
            return;
        }

        let bytes = |word: &[u32; WORDS]| {
            let mut bytes = [0; RECORD_BYTES];
            for (dst, w) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(word) {
                *dst = w.to_le_bytes();
            }
            bytes
        };
        // Walk backwards through page versions. Consecutive records
        // between two uploads share a map. A zero pointer uses live VRAM.
        let mut next = batch.versions.len();
        let mut map = core::array::from_fn::<_, 512, _>(|i| (i as u32 * 2048).to_le_bytes());
        let mut pointer = 0;
        // PSMT8H/4HL/4HH can read unused Z24 high bits. Copy those
        // pages into immutable storage to avoid racing a Z word store.
        let mut frozen = next;
        for (i, &bits) in batch.high.0.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let page = i * 64 + bits.trailing_zeros() as usize;
                let offset = SAVED + frozen * PAGE;
                map[page] = ((offset / 4) as u32).to_le_bytes();
                copy(
                    offset,
                    &gs.raster.as_ref().unwrap().vram.as_slice()[page * PAGE..(page + 1) * PAGE],
                );
                frozen += 1;
                bits &= bits - 1;
            }
        }
        if frozen != next {
            let offset = MAPS + next * 2048;
            pointer = (offset / 4) as u32;
            copy(offset, map.as_flattened());
        }
        for (i, record) in records.iter().enumerate().rev() {
            let mut record = *record;
            let previous = next;
            while next > 0 && batch.versions[next - 1].0 > first + i {
                next -= 1;
                let offset = SAVED + next * PAGE;
                map[batch.versions[next].1] = ((offset / 4) as u32).to_le_bytes();
                copy(offset, &batch.saved[next * PAGE..(next + 1) * PAGE]);
            }
            if previous != next {
                let offset = MAPS + next * 2048;
                pointer = (offset / 4) as u32;
                copy(offset, map.as_flattened());
            }
            record[41] = pointer;
            copy(RECORDS + RECORD_BYTES * i, &bytes(&record));
        }
        // A retry can begin inside a pass. Recompute bounds only from
        // unsent commands and rebase their indices to this submission.
        for pass in 0..=batch.pass {
            let begin = batch.starts[pass].max(first);
            let end = if pass < batch.pass {
                batch.starts[pass + 1]
            } else {
                batch.records.len()
            };
            if end <= begin {
                continue;
            }
            let mut lo = [2048; 2];
            let mut hi = [0; 2];
            for record in &batch.records[begin..end] {
                for axis in 0..2 {
                    let shift = 16 * axis;
                    lo[axis] = lo[axis].min((record[0] >> shift) & 65535);
                    hi[axis] = hi[axis].max((record[1] >> shift) & 65535);
                }
            }
            // The same invocation must own both halves of a 16-bit word.
            lo[0] &= !15;
            self.grid = core::array::from_fn(|i| (hi[i] - lo[i]).div_ceil(16));
            self.passes[self.count] = [
                (begin - first) as u32,
                (end - begin) as u32,
                lo[0] | lo[1] << 16,
                self.grid[0] | self.grid[1] << 16,
            ];
            self.count += 1;
        }
        let mut packed = [0; RECORDS - HEADER];
        let header = [records.len() as u32, self.count as u32];
        let values = header
            .iter()
            .chain(self.passes[..self.count].as_flattened());
        for (dst, v) in packed.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            *dst = v.to_le_bytes();
        }
        copy(HEADER, &packed);
    }
}

impl Raster {
    pub(super) fn prepare_transfer(&mut self, blit: bool) {
        if self.batch.records.is_empty() || self.batch.transfer_checked {
            return;
        }
        let size = self.regs[0x52];
        let width = size as usize & 4095;
        let height = (size >> 32) as usize & 4095;
        if width == 0 || height == 0 {
            return;
        }
        let footprint = |shift: u32| {
            let pos = self.regs[0x51] >> shift;
            let x = pos as usize & 2047;
            let y = (pos >> 16) as usize & 2047;
            let span = |a, n| {
                if a + n > 2048 {
                    (0, 2047)
                } else {
                    (a, a + n - 1)
                }
            };
            let (x, right) = span(x, width);
            let (y, bottom) = span(y, height);
            Pages::rect(
                Surface::transfer(self.regs[0x50] >> shift),
                x,
                y,
                right,
                bottom,
            )
        };
        let dst = footprint(32);
        let batch = &mut self.batch;
        let target = |p: Pages| p.intersects(batch.targets);
        if target(dst) || blit && target(footprint(0)) {
            self.checkpoint();
            return;
        }
        // Disjoint writes go straight to the dirty-page staging path.
        // A changed texture must retain its pre-upload value for all
        // pending consumers, including CPU replay after context loss.
        for i in 0..8 {
            let mut bits = dst.0[i] & batch.live.0[i];
            while bits != 0 {
                if batch.versions.len() + batch.high.count() == HISTORY {
                    self.checkpoint();
                    return;
                }
                let page = i * 64 + bits.trailing_zeros() as usize;
                batch.versions.push((batch.records.len(), page));
                batch
                    .saved
                    .extend_from_slice(&self.vram.as_slice()[page * PAGE..(page + 1) * PAGE]);
                bits &= bits - 1;
            }
            batch.live.0[i] &= !dst.0[i];
        }
        batch.transfer_checked = true;
    }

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
            // No allocations on the rendering thread after setup.
            if self.batch.saved.try_reserve_exact(PAGE * HISTORY).is_ok()
                && self.batch.versions.try_reserve_exact(HISTORY).is_ok()
            {
                let _ = self.batch.records.try_reserve_exact(CAPACITY);
            }
        }
    }

    pub(super) fn defer(&mut self, kind: u64, v: [Vertex; 3]) -> bool {
        #[cfg(feature = "ps2-metrics")]
        let samples = if self.batch.records.capacity() != 0 {
            let samples = self.coverage(kind, v);
            self.activity.covered += samples;
            samples
        } else {
            0
        };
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
        let zfmt = (zbuf >> 24 & 15) as u8;
        if prim & 128 != 0
            || !matches!(fb.format, 0 | 1 | 2 | 10)
            || fb.width == 0
            || depth && !matches!(zfmt, 0 | 1 | 2 | 10)
        {
            return false;
        }
        let copy = if prim & 16 != 0 {
            self.sprite_copy(v[0], v[1])
        } else {
            None
        };
        let tex = self.regs[6 + ctx];
        let clamp = self.regs[8 + ctx];
        let clut = self.regs[0x1c];
        let last = match kind {
            0 => 0,
            6 => 1,
            _ => 2,
        };
        let verts = &v[..=last];
        // Signed 16-bit coordinates and a bounded extent keep every
        // edge product and determinant representable in a shader int.
        if verts.iter().any(|p| {
            i16::try_from(p.x).is_err()
                || i16::try_from(p.y).is_err()
                || prim & (16 | 256) == 16 && p.stq.iter().any(|&x| !f32::from_bits(x).is_finite())
        }) || kind == 6 && prim & (16 | 256) == 16
        {
            return false;
        }
        for f in [|p: &Vertex| p.x, |p: &Vertex| p.y] {
            if verts.iter().map(f).max().unwrap() - verts.iter().map(f).min().unwrap() > 32767 {
                return false;
            }
        }
        let sc = self.regs[0x40 + ctx];
        let bounds = |f: fn(&Vertex) -> i32, clip: u64| {
            let min = verts.iter().map(f).min().unwrap().max(0) as u32;
            let max = verts.iter().map(f).max().unwrap().max(0) as u32;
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
        if last == 0 && (v[0].x < 0 || v[0].y < 0) {
            return true;
        }
        let (x0, x1) = bounds(|p| p.x, sc);
        let (y0, y1) = bounds(|p| p.y, sc >> 32);
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        // Independent invocations must never alias through pitch or wrap.
        let rows = if fb.bits() == 16 && (!depth || zfmt & 2 != 0) {
            64
        } else {
            32
        };
        if x1 as usize > fb.width * 64 || y1.div_ceil(rows) as usize * fb.width > 512 {
            return false;
        }
        let pixels = |s| {
            Pages::rect(
                s,
                x0 as usize,
                y0 as usize,
                x1 as usize - 1,
                y1 as usize - 1,
            )
        };
        let color = pixels(fb);
        let zbase = zbuf as u32 & 511 | u32::from(zfmt) << 11;
        let z = if depth {
            pixels(Surface {
                base: (zbuf as usize & 511) * 32,
                width: fb.width,
                format: zfmt | 48,
            })
        } else {
            Pages::default()
        };
        let mut high = Pages::default();
        let texture = if let Some(r) = copy {
            if v[0].x < 0 || v[0].y < 0 {
                return false;
            }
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
        } else if prim & 16 != 0 {
            let Some((mut pages, palette)) = Pages::texture(tex, clamp, clut) else {
                return false;
            };
            if depth && zfmt == 1 && matches!(Surface::texture(tex).format, 27 | 36 | 44) {
                for i in 0..8 {
                    high.0[i] = pages.0[i] & z.0[i];
                    pages.0[i] &= !z.0[i];
                }
                if high.count() > HISTORY {
                    return false;
                }
            }
            pages.insert(palette);
            pages
        } else {
            Pages::default()
        };
        // A different Z mapping can send two screen coordinates to one
        // address. Reject that case and both directions of texture feedback.
        if color.intersects(z) || texture.intersects(color) || texture.intersects(z) {
            return false;
        }
        let batch = &mut self.batch;
        let mut frozen = batch.high;
        frozen.insert(high);
        if batch.records.len() == CAPACITY
            || frozen.count() + batch.versions.len() > HISTORY
            || batch.pass != 0 && high.count() != 0
        {
            self.checkpoint();
        }
        let batch = &mut self.batch;
        if batch
            .records
            .get(batch.starts[batch.pass])
            .is_some_and(|r| r[2] != frame as u32)
            || depth && batch.zbase.is_some_and(|base| base != zbase)
            || color.intersects(batch.depth)
            || z.intersects(batch.color)
            || texture.intersects(batch.color)
            || texture.intersects(batch.depth)
            || batch.texture.intersects(color)
            || batch.texture.intersects(z)
        {
            // Across draws a compute dependency suffices. A high-byte
            // snapshot can span only one pass because a previous pass
            // might have changed those bits on the device.
            if batch.pass + 1 == PASSES || batch.high.count() != 0 || high.count() != 0 {
                self.checkpoint();
            } else {
                batch.pass += 1;
                batch.starts[batch.pass] = batch.records.len();
                batch.color = Pages::default();
                batch.depth = Pages::default();
                batch.texture = Pages::default();
                batch.zbase = None;
            }
        }
        self.batch.targets.insert(color);
        self.batch.targets.insert(z);
        self.batch.high.insert(high);
        self.batch.color.insert(color);
        self.batch.depth.insert(z);
        self.batch.texture.insert(texture);
        self.batch.live.insert(texture);
        self.batch.transfer_checked = false;
        if depth {
            self.batch.zbase = Some(zbase);
        }
        let alpha = self.regs[0x42 + ctx];
        let flags = (prim as u32 & 2047 & !8)
            | (u32::from(gouraud) << 3)
            | (u32::from(depth) << 16)
            | (u32::from(copy.is_some()) << 17)
            | ((self.regs[0x14 + ctx] as u32 & 32) << 13)
            | ((self.regs[0x45] as u32 & 1) << 19)
            | (u32::from(last == 2 && depth && v.iter().any(|p| p.z != v[2].z)) << 20)
            | ((self.regs[0x22] as u32 & 3) << 11)
            | ((self.regs[0x4a + ctx] as u32 & 1) << 13)
            | ((self.regs[0x49] as u32 & 1) << 14)
            | ((self.regs[0x46] as u32 & 1) << 15);
        // 0..16 retain the flat/sprite prefix. 16..30 hold vertex
        // attributes, 30..41 the texture, fog and dither registers.
        let mut record = [0; WORDS];
        record[..9].copy_from_slice(&[
            x0 | y0 << 16,
            x1 | y1 << 16,
            frame as u32,
            (frame >> 32) as u32,
            flags,
            v[last].rgba,
            alpha as u32,
            (alpha >> 32) as u32,
            test,
        ]);
        for (n, p) in verts.iter().enumerate() {
            record[9 + n] = p.x as u16 as u32 | (p.y as u32) << 16;
            record[18 + n] = u32::from(p.uv[0]) | u32::from(p.uv[1]) << 16;
            record[21 + 3 * n..24 + 3 * n].copy_from_slice(&p.stq);
            record[37] |= u32::from(p.fog) << (8 * n);
        }
        record[16] = v[0].z;
        record[17] = v[1].z;
        for (at, reg) in [
            (30, tex),
            (32, clamp),
            (34, self.regs[0x3b]),
            (39, self.regs[0x44]),
        ] {
            record[at] = reg as u32;
            record[at + 1] = (reg >> 32) as u32;
        }
        record[36] = clut as u32;
        record[38] = self.regs[0x3d] as u32;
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
            self.batch.samples += samples;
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
        // Undo the staged overwrites, then swap them back at each draw
        // boundary. Saved pages never overlap a color or depth target.
        let swap = |gs: &mut Self, saved: &mut [u8], i: usize| {
            let page = batch.versions[i].1;
            saved[i * PAGE..(i + 1) * PAGE]
                .swap_with_slice(&mut gs.vram.as_mut_slice()[page * PAGE..(page + 1) * PAGE]);
        };
        for i in (0..batch.versions.len()).rev() {
            swap(self, &mut batch.saved, i);
        }
        let mut next = 0;
        for (index, r) in batch.records.iter().enumerate() {
            while next < batch.versions.len() && batch.versions[next].0 == index {
                swap(self, &mut batch.saved, next);
                next += 1;
            }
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
                    | (u64::from(r[15] >> 11 & 15) << 24)
                    | (u64::from(r[15] >> 10 & 1) << 32)
            } else {
                1 << 32
            };
            let pair = |i: usize| u64::from(r[i]) | u64::from(r[i + 1]) << 32;
            self.regs[6 + ctx] = pair(30);
            self.regs[8 + ctx] = pair(32);
            self.regs[0x14 + ctx] = (flags as u64 >> 13) & 32;
            self.regs[0x1c] = u64::from(r[36]);
            self.regs[0x3b] = pair(34);
            self.regs[0x3d] = u64::from(r[38]);
            self.regs[0x44] = pair(39);
            self.regs[0x45] = u64::from(flags >> 19 & 1);
            let v = core::array::from_fn(|n| Vertex {
                x: r[9 + n] as i16 as i32,
                y: (r[9 + n] as i32) >> 16,
                rgba: if prim & 8 != 0 && n < 2 {
                    r[12 + n]
                } else {
                    r[5]
                },
                z: if n < 2 { r[16 + n] } else { r[14] },
                uv: [r[18 + n] as u16, (r[18 + n] >> 16) as u16],
                stq: r[21 + 3 * n..24 + 3 * n].try_into().unwrap(),
                fog: (r[37] >> (8 * n)) as u8,
            });
            if flags & (1 << 17) != 0 {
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
        for i in next..batch.versions.len() {
            swap(self, &mut batch.saved, i);
        }
        self.regs = registers;
        batch.clear();
        self.batch = batch;
    }
}
