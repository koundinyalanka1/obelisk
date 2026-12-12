//! Independent draws share a native dispatch. A 16x16-pixel map conservatively
//! excludes texture reads that could race a write on another GPU workgroup.
use super::{Batch, DRAW, TEXTURED};

#[derive(Default)]
pub struct VramTiles([u64; 32]);

impl VramTiles {
    pub fn mark(&mut self, batch: &Batch) {
        self.destinations(batch, |tiles, mask| {
            *tiles |= mask;
            false
        });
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
        stats: Option<&mut super::DrawStats>,
    ) {
        let start = stats.as_ref().map(|_| std::time::Instant::now());
        let mut bytes = 0;
        for (band, &columns) in self.0.iter().enumerate() {
            let base = band * 16 * 1024;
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
        reads.copy_pixels(&source, &mut dest, None);
        for index in [0, 32 * 1024 + 32, 300 * 1024, 300 * 1024 + 1023] {
            assert_eq!(dest[index], 0x1234);
        }
        assert_eq!(dest[500 * 1024 + 128], 0);
        assert!(dirty.take_sources(&batch).is_empty());
        dirty.copy_pixels(&source, &mut dest, None);
        assert_eq!(dest[500 * 1024 + 128], 0x1234);
    }
}
