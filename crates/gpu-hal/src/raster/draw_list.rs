//! Independent draws share a native dispatch. A 16x16-pixel map conservatively
//! excludes texture reads that could race a write on another GPU workgroup.
use super::{Batch, DRAW, Material, TEXTURED};

#[derive(Default)]
pub struct VramTiles([u64; 32]);

impl VramTiles {
    #[cfg(feature = "gpu-timing")]
    pub(super) fn mark(&mut self, batch: &Batch) {
        self.destinations(batch, |tiles, mask| {
            *tiles |= mask;
            false
        });
    }

    pub fn overlaps_source(&mut self, next: &Batch) -> bool {
        self.sources(next, |tiles, mask| *tiles & mask != 0)
    }

    fn columns(x: u32, width: u32) -> u64 {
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
        b.materials.entries[b.material_count] = Material {
            mode: next.mode,
            mask: next.mask,
            window: next.window,
            flags: next.flags,
            palette: next.palette,
        };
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
