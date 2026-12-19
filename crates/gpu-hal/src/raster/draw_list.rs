//! Independent draws share a native dispatch. A 16x16-pixel map conservatively
//! excludes texture reads that could race a write on another GPU workgroup.
use super::{Batch, DRAW, TEXTURED};

#[derive(Clone, Default)]
pub struct VramTiles([u64; 32]);

impl VramTiles {
    pub fn mark(&mut self, batch: &Batch) {
        self.destinations(batch, |tiles, mask| {
            *tiles |= mask;
            false
        });
    }

    /// A texture page covers the full height of one 256-row half of VRAM.
    /// Collapse the complete list's destinations once for all page tests.
    #[cfg(feature = "geometry-timing")]
    pub(super) fn written_columns(&self) -> [u64; 2] {
        let halves = self.0.as_chunks::<16>().0;
        core::array::from_fn(|half| halves[half].iter().fold(0, |a, b| a | b))
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&row| row == 0)
    }

    pub fn merge(&mut self, other: &Self) {
        for (row, writes) in self.0.iter_mut().zip(&other.0) {
            *row |= writes;
        }
    }

    /// Remove only tiles containing the texture page or CLUT about to be sampled.
    pub fn take_sources(&mut self, batch: &Batch) -> Self {
        let mut reads = Self::default();
        reads.sources(batch, |row, mask| {
            *row |= mask;
            false
        });
        for (dirty, read) in self.0.iter_mut().zip(&mut reads.0) {
            *read &= *dirty;
            *dirty &= !*read;
        }
        reads
    }

    /// Called only after the native writer has completed. Runs on adjacent
    /// tile columns share a copy, including one copy per full-width band.
    pub fn copy_pixels(
        &self,
        source: &[u16],
        dest: &mut [u16],
        edits: &Batch,
        stats: Option<&mut super::DrawStats>,
    ) {
        let start = stats.as_ref().map(|_| std::time::Instant::now());
        let mut bytes = 0;
        for (band, &columns) in self.0.iter().enumerate() {
            if columns == 0 {
                continue;
            }
            let row = band * 16;
            let base = row * 1024;
            // CPU edits in the machine batch are newer than all submitted
            // GPU writes. Never overwrite one on a checkpoint, a masked
            // upload of a neighboring pixel or an interrupted transfer.
            if row < edits.upload_end as usize && row + 16 > edits.upload_start as usize {
                for (dy, &edited) in edits.upload_columns[row..row + 16].iter().enumerate() {
                    let mut bits = columns & !edited;
                    while bits != 0 {
                        let first = bits.trailing_zeros();
                        let width = (bits >> first).trailing_ones();
                        let offset = base + dy * 1024 + first as usize * 16;
                        let len = width as usize * 16;
                        dest[offset..offset + len].copy_from_slice(&source[offset..offset + len]);
                        bytes += len * 2;
                        bits &= !(u64::MAX >> (64 - width) << first);
                    }
                }
                continue;
            }
            if columns == u64::MAX {
                let range = base..base + 16 * 1024;
                dest[range.clone()].copy_from_slice(&source[range]);
                bytes += 16 * 1024 * 2;
                continue;
            }
            let mut bits = columns;
            while bits != 0 {
                let first = bits.trailing_zeros();
                let width = (bits >> first).trailing_ones();
                let x = first as usize * 16;
                let len = width as usize * 16;
                for y in 0..16 {
                    let offset = base + y * 1024 + x;
                    let range = offset..offset + len;
                    dest[range.clone()].copy_from_slice(&source[range]);
                }
                bytes += len * 16 * 2;
                bits &= !(u64::MAX >> (64 - width) << first);
            }
        }
        if let (Some(s), Some(start)) = (stats, start) {
            s.vram_copy_host_ns += start.elapsed().as_nanos() as u64;
            s.download_bytes += bytes as u64;
        }
    }

    pub fn overlaps_source(&mut self, next: &Batch) -> bool {
        self.sources(next, |tiles, mask| *tiles & mask != 0)
    }

    /// Refine a possible page overlap only for the ordered geometry path.
    /// Include the incoming command itself, since it can read its own writes.
    /// The palette may be reloaded in full, independently of the selected UVs.
    #[cfg(feature = "geometry-timing")]
    pub(super) fn conflicts_with_samples(&self, batch: &Batch) -> bool {
        let mut writes = Self(self.0);
        writes.mark(batch);
        let (x, y, width, _) = batch.sources()[1];
        if writes.0[(y >> 4) as usize] & Self::columns(x, width) != 0 {
            return true;
        }

        // Use the guest sampler's address calculation without fetching VRAM
        // or touching cache state. Every aligned four-word refill is wholly
        // inside its sample's 16x16 tile, even across a wrapped texture page.
        let page = super::texture::TexturePage::new(batch.mode, batch.window, batch.clut as u16);
        for row in &batch.rows[..batch.count as usize] {
            let (mut u, mut v) = (row.base[3], row.base[4]);
            for i in 0..row.length as usize {
                let sx = page.span_u((u >> 12) as u8, batch.mode, batch.flags, i);
                let (x, y, _) = page.address(sx, (v >> 12) as u8);
                if writes.0[y >> 4] & (1 << (x >> 4)) != 0 {
                    return true;
                }
                u = u.wrapping_add(row.step[3]);
                v = v.wrapping_add(row.step[4]);
            }
        }
        false
    }

    /// Does staging this CPU edit require preserving GPU-owned neighbors?
    #[cfg(feature = "geometry-timing")]
    pub fn overlaps_upload(&self, row: usize, x: usize, len: usize) -> bool {
        self.0[row / (16 * 1024)] & Self::columns(x as u32, len as u32) != 0
    }

    // A host upload stages 16-pixel runs. Preserve the other pixels in
    // each touched tile, including the opposite edge on a wrapped upload.
    pub fn take_upload_tiles(&mut self, row: usize, x: usize, len: usize) -> Option<Self> {
        let band = row / (16 * 1024);
        let affected = self.0[band] & Self::columns(x as u32, len as u32);
        if affected == 0 {
            return None;
        }
        self.0[band] &= !affected;
        let mut result = Self::default();
        result.0[band] = affected;
        Some(result)
    }

    pub(super) fn columns(x: u32, width: u32) -> u64 {
        if width == 0 {
            return 0;
        }
        let count = ((x & 15) + width).div_ceil(16).min(64);
        (u64::MAX >> (64 - count)).rotate_left(x / 16)
    }

    fn sources(&mut self, batch: &Batch, mut visit: impl FnMut(&mut u64, u64) -> bool) -> bool {
        batch.flags & TEXTURED != 0
            && batch.sources().into_iter().any(|(x, y, width, height)| {
                let columns = Self::columns(x, width);
                self.0[(y / 16) as usize..=((y + height - 1) / 16) as usize]
                    .iter_mut()
                    .any(|tiles| visit(tiles, columns))
            })
    }

    fn destinations(
        &mut self,
        batch: &Batch,
        mut visit: impl FnMut(&mut u64, u64) -> bool,
    ) -> bool {
        batch.rows[..batch.count as usize].iter().any(|span| {
            let tiles = &mut self.0[(span.address >> 14) as usize];
            visit(tiles, Self::columns(span.address & 1023, span.length))
        })
    }
}

pub struct DrawList {
    pub batch: Box<Batch>,
    reads: VramTiles,
    writes: VramTiles,
}

impl Default for DrawList {
    fn default() -> Self {
        let mut list = Self {
            batch: Batch::new(),
            reads: VramTiles::default(),
            writes: VramTiles::default(),
        };
        list.reset();
        list
    }
}

impl DrawList {
    pub fn take_written_tiles(&mut self) -> VramTiles {
        core::mem::take(&mut self.writes)
    }

    pub fn reset(&mut self) {
        self.batch.begin(DRAW, 0, 0);
        self.reads.0.fill(0);
        self.writes.0.fill(0);
    }

    /// The CPU must see earlier writes before calculating guest texture timing.
    pub fn writes_source_of(&mut self, next: &Batch) -> bool {
        self.batch.count != 0 && self.writes.overlaps_source(next)
    }

    pub fn can_append(&mut self, next: &Batch) -> bool {
        self.batch.material_count < self.batch.materials.entries.len()
            && (self.batch.count + next.count) as usize <= self.batch.rows.len()
            && !self
                .reads
                .destinations(next, |tiles, mask| *tiles & mask != 0)
    }

    pub fn append(&mut self, next: &Batch) {
        let b = &mut *self.batch;
        let start = b.count as usize;
        let end = start + next.count as usize;
        b.rows[start..end].copy_from_slice(&next.rows[..next.count as usize]);
        b.materials.indices[start..end].fill(b.material_count as u32);
        let material = &mut b.materials.entries[b.material_count];
        material[..4].copy_from_slice(&[next.mode, next.mask, next.window, next.flags]);
        material[4..].copy_from_slice(&next.palette);
        b.material_count += 1;
        b.count += next.count;
        let mark = |tiles: &mut u64, mask| {
            *tiles |= mask;
            false
        };
        self.reads.sources(next, mark);
        self.writes.destinations(next, mark);
    }
}

#[cfg(test)]
mod residency_tests {
    use super::*;

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn disjoint_samples_join_until_a_later_span_reads_a_written_tile() {
        use crate::raster::{OrderedDraws, Span};

        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 0);
        draw.push(Span::new(32 * 1024 + 3, 1));
        assert!(list.append(&draw));
        assert!(list.append_clear(true));
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(400 * 1024, 2));
        assert!(list.append(&draw));
        // V goes from 48 to 47, U from 255 to 0. The last sample reads
        // the tile containing the earlier write, even after the cache clear.
        let mut row = Span::new(401 * 1024, 2);
        row.base[3] = -4096;
        row.step[3] = 4096;
        row.base[4] = 48 << 12;
        row.step[4] = -1;
        draw.push(row);
        assert!(!list.append(&draw));
        draw.rows[1].length = 1;
        assert!(list.append(&draw));
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn sample_tiles_include_sprite_correction_window_and_full_cache_lines() {
        use crate::raster::{SPRITE, Span};

        let mut draw = Batch::new();
        for depth in 0..4 {
            let shift = 2 - depth.min(2);
            draw.begin(DRAW, depth << 7, 0);
            draw.flags = TEXTURED | SPRITE | (1 << 5);
            draw.clut = 500 << 6;
            draw.window = 0;
            let mut row = Span::new(32 * 1024 + 15, 1);
            row.base[3] = (16 << shift) << 12;
            row.base[4] = 32 << 12;
            draw.push(row);
            let writes = VramTiles::default();
            // The odd sprite lane steps back from word 16 onto word 15.
            assert!(writes.conflicts_with_samples(&draw));
            draw.mode |= 1 << 12;
            assert!(!writes.conflicts_with_samples(&draw));
            // Replace U's tile bit, leaving the destination in the same
            // refill line as the sampled word even though the words differ.
            draw.window = (2 << shift) | (1 << 5) | (1 << 15);
            draw.rows[0].address = 40 * 1024 + 3;
            assert!(writes.conflicts_with_samples(&draw));
            draw.rows[0].address = 48 * 1024;
            assert!(!writes.conflicts_with_samples(&draw));
        }
    }

    #[test]
    fn pending_blocks_survive_full_and_partial_tile_readback() {
        let mut edits = Batch::new();
        edits.clear_upload();
        edits.upload_span(15 * 1024, 1008, 32);
        edits.upload_span(16 * 1024, 16, 16);
        let mut dirty = VramTiles::default();
        dirty.0[0] = u64::MAX;
        dirty.0[1] = 7;
        let source = vec![0x4321; 1024 * 512];
        let mut dest = vec![0x1234; source.len()];
        let mut stats = super::super::DrawStats::default();
        dirty.copy_pixels(&source, &mut dest, &edits, Some(&mut stats));
        for (i, &pixel) in dest[..32 * 1024].iter().enumerate() {
            let (x, y) = (i % 1024, i / 1024);
            let written = y < 16 || x < 48;
            let newer = y == 15 && !(16..1008).contains(&x) || y == 16 && (16..32).contains(&x);
            assert_eq!(pixel, if written && !newer { 0x4321 } else { 0x1234 });
        }
        assert_eq!(stats.download_bytes, (16 * (1024 + 48) - 48) * 2);
        edits.clear_upload();
        dirty.copy_pixels(&source, &mut dest, &edits, None);
        assert_eq!(dest[15 * 1024], 0x4321);
        assert_eq!(dest[16 * 1024 + 16], 0x4321);
    }

    #[test]
    fn texture_and_wrapped_palette_gather_only_dirty_tiles_once() {
        let mut dirty = VramTiles::default();
        let mut batch = Batch::new();
        batch.begin(DRAW, 0, 0);
        for address in [0, 32 * 1024 + 32, 300 * 1024 + 1018, 500 * 1024 + 128] {
            batch.push(super::super::Span::new(address, 16));
        }
        dirty.mark(&batch);
        batch.begin(DRAW, 1 << 7, 0);
        batch.flags = TEXTURED;
        batch.clut = 300 * 64 + 63;
        batch.push(super::super::Span::new(800, 1));
        let reads = dirty.take_sources(&batch);
        let source = vec![0x1234; 1024 * 512];
        let mut dest = vec![0; source.len()];
        let mut edits = Batch::new();
        edits.clear_upload();
        reads.copy_pixels(&source, &mut dest, &edits, None);
        for index in [0, 32 * 1024 + 32, 300 * 1024, 300 * 1024 + 1023] {
            assert_eq!(dest[index], 0x1234);
        }
        assert_eq!(dest[500 * 1024 + 128], 0);
        assert!(dirty.take_sources(&batch).is_empty());
        dirty.copy_pixels(&source, &mut dest, &edits, None);
        assert_eq!(dest[500 * 1024 + 128], 0x1234);
    }
}
