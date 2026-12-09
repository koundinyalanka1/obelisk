#[cfg(any(test, feature = "vulkan"))]
use super::Batch;
use core::ops::Range;

/// One bit per 32 RGB555 pixels. Keep this map with the single outstanding
/// native command. The batch that produced it can be reused immediately.
pub(crate) struct Readback {
    rows: [u32; 512],
}

impl Readback {
    #[cfg(any(test, feature = "vulkan"))]
    pub(crate) fn new() -> Self {
        Self { rows: [0; 512] }
    }

    #[cfg(any(test, feature = "vulkan"))]
    pub(crate) fn prepare(&mut self, batch: &Batch) -> Option<Range<usize>> {
        self.rows.fill(0);
        batch.written_with(|span| {
            if span.length == 0 {
                return;
            }
            let x = span.address & 1023;
            let blocks = ((x % 32) + span.length).div_ceil(32).min(32);
            // Fills and VRAM copies wrap horizontally within the same row.
            let mask = (u32::MAX >> (32 - blocks)).rotate_left(x / 32);
            self.rows[(span.address >> 10) as usize] |= mask;
        })
    }

    /// Copy consecutive marked blocks in one operation, including across
    /// row boundaries for full-width transfers. Return the actual byte count.
    fn copy(&self, src: &[u16], dst: &mut [u16], extent: Range<usize>) -> usize {
        if extent.is_empty() {
            return 0;
        }
        let mut bytes = 0;
        let mut copy = |range: Range<usize>| {
            let range = range.start.max(extent.start)..range.end.min(extent.end);
            if range.is_empty() {
                return;
            }
            bytes += range.len() * size_of::<u16>();
            dst[range.clone()].copy_from_slice(&src[range]);
        };
        let mut pending = 0..0;
        let first_row = extent.start / 1024;
        let rows = &self.rows[first_row..extent.end.div_ceil(1024)];
        for (row, &blocks) in rows.iter().enumerate() {
            let row_start = (first_row + row) * 1024;
            let mut mask = u64::from(blocks);
            while mask != 0 {
                let first = mask.trailing_zeros();
                let end = first + (mask >> first).trailing_ones();
                let start_pixel = row_start + first as usize * 32;
                if start_pixel != pending.end {
                    if !pending.is_empty() {
                        copy(pending);
                    }
                    pending = start_pixel..start_pixel;
                }
                pending.end = row_start + end as usize * 32;
                mask &= u64::MAX << end;
            }
        }
        if !pending.is_empty() {
            copy(pending);
        }
        bytes
    }
}

/// Metal uses a contiguous copy from shared memory. Vulkan supplies its
/// marked regions to reduce reads from mapped device memory.
pub(crate) fn copy_vram(
    src: &[u16],
    dst: &mut [u16],
    extent: Range<usize>,
    regions: Option<&Readback>,
    stats: Option<&mut super::DrawStats>,
) {
    let start = stats.as_ref().map(|_| std::time::Instant::now());
    let enclosing = extent.len() * size_of::<u16>();
    let copied = if let Some(regions) = regions {
        regions.copy(src, dst, extent)
    } else {
        dst[extent.clone()].copy_from_slice(&src[extent]);
        enclosing
    };
    if let (Some(start), Some(stats)) = (start, stats) {
        stats.vram_copy_host_ns += start.elapsed().as_nanos() as u64;
        stats.download_bytes += copied as u64;
        stats.enclosing_bytes += enclosing as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{COPY, Span};

    #[test]
    fn copies_only_touched_blocks_across_gaps_wrap_and_map_reuse() {
        let mut batch = Batch::new();
        let mut map = Readback::new();
        let src = vec![1; 1024 * 512];
        let mut dst = vec![0; src.len()];
        batch.begin(COPY, 0, 0);
        for (address, length) in [
            (1023, 2),
            (31, 2),
            (32, 1),
            (2 * 1024 + 64, 0),
            (510 * 1024 + 7, 1024),
            (511 * 1024, 32),
        ] {
            batch.push(Span::new(address, length));
        }
        let extent = map.prepare(&batch).unwrap();
        assert_eq!(map.copy(&src, &mut dst, 31..33), 4);
        let mut stats = crate::raster::DrawStats::default();
        copy_vram(&src, &mut dst, extent.clone(), Some(&map), Some(&mut stats));
        assert_eq!(stats.download_bytes, (64 + 32 + 1024 + 32) * 2);
        assert_eq!(stats.enclosing_bytes, (extent.len() * 2) as u64);
        for (i, pixel) in dst.into_iter().enumerate() {
            let touched =
                i < 64 || (992..1024).contains(&i) || (510 * 1024..511 * 1024 + 32).contains(&i);
            assert_eq!(pixel, u16::from(touched));
        }
        batch.begin(COPY, 0, 0);
        batch.push(Span::new(1, 1));
        let extent = map.prepare(&batch).unwrap();
        assert_eq!(map.copy(&src, &mut vec![0; src.len()], extent), 64);
        batch.rows[0].base[0] = -1;
        assert!(map.prepare(&batch).is_none());
    }
}
