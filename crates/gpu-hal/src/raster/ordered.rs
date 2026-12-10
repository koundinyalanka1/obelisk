//! One ordered dispatch carries several primitives and a receipt for each.
//! The PS1 cache, palette and VRAM advance between commands inside the shader.
//!
//! The native layout reuses Batch's existing storage bindings. `heads[0]` is
//! the command count. Each eight-word header stores the exclusive span end,
//! mode, mask and cache-clear epoch, texture window, palette selector, flags
//! and two GPU-written costs. In the separately bound index buffer, the first
//! 2,048 words describe spans, the next 512 hold active-row list heads, and
//! the remainder stores eight fixed-point cost coefficients per command.
use super::{Batch, DRAW, Span, TEXTURED, VramTiles};

pub(super) const PARALLEL_ORDERED: u32 = 3;
pub(super) const ORDERED_HEADS: usize = 2048;
#[cfg(any(feature = "vulkan", target_os = "ios"))]
pub(crate) const SCRATCH_BYTES: usize = (81920 + 1024 * 256 + 64 * 256 + 1280) * 4;
const HEADER: usize = 8;
const MAX_DRAWS: usize = 63;
const CLEAR_TEXELS: u32 = 1 << 30;
const CLEAR_PALETTE: u32 = 1 << 31;

pub struct OrderedDraws {
    pub batch: Box<Batch>,
    pub consumed: usize,
    count: usize,
    pixels: u32,
    writes: VramTiles,
}

impl Default for OrderedDraws {
    fn default() -> Self {
        let mut list = Self {
            batch: Batch::new(),
            consumed: 0,
            count: 0,
            pixels: 0,
            writes: VramTiles::default(),
        };
        list.reset();
        list
    }
}

impl OrderedDraws {
    pub fn reset(&mut self) {
        self.batch.begin(PARALLEL_ORDERED, 0, 0);
        self.batch.heads[0] = 0;
        self.count = 0;
        self.pixels = 0;
        self.writes = VramTiles::default();
        self.consumed = 0;
    }

    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn append(&mut self, draw: &Batch) -> bool {
        let first = self.batch.count as usize;
        let end = first + draw.count as usize;
        if draw.kind != DRAW || self.count == MAX_DRAWS || end >= ORDERED_HEADS {
            return false;
        }
        let pixels = draw.rows[..draw.count as usize]
            .iter()
            .map(|r| r.length)
            .sum::<u32>();
        if self.pixels + pixels >= 32768
            || (draw.flags & TEXTURED != 0
                && (draw.writes_texture_source() || self.writes.overlaps_source(draw)))
        {
            return false;
        }
        self.writes.mark(draw);
        self.add_rows(draw, &draw.rows[..draw.count as usize], pixels);
        true
    }

    /// A large standalone primitive can span several GPU scratch buffers.
    /// Preserve row boundaries so the guest's row minimum is charged once.
    pub fn single_chunk(&mut self, draw: &Batch, first: usize) -> usize {
        self.reset();
        let mut pixels = 0;
        let mut end = first;
        for row in draw.rows[first..draw.count as usize]
            .iter()
            .take(ORDERED_HEADS - 1)
        {
            if pixels + row.length >= 32768 {
                break;
            }
            pixels += row.length;
            end += 1;
        }
        self.add_rows(draw, &draw.rows[first..end], pixels);
        self.prepare();
        end
    }

    pub fn duration(&self, command: usize) -> u32 {
        let at = 1 + command * HEADER;
        self.batch.heads[at + 6] + self.batch.heads[at + 7]
    }

    fn add_rows(&mut self, draw: &Batch, rows: &[Span], pixels: u32) {
        let first = self.batch.count as usize;
        let end = first + rows.len();
        self.pixels += pixels;
        let at = 1 + self.count * HEADER;
        let rates = 2560 + self.count * 8;
        self.batch.materials.indices[rates..rates + 8].copy_from_slice(&draw.heads[..8]);
        self.batch.heads[at..at + HEADER].copy_from_slice(&[
            end as u32,
            draw.mode,
            draw.mask,
            draw.window,
            draw.clut,
            draw.flags,
            0,
            0,
        ]);
        self.batch.rows[first..end].copy_from_slice(rows);
        self.batch.count = end as u32;
        self.count += 1;
        self.batch.heads[0] = self.count as u32;
    }

    fn clear_flag(all: bool) -> u32 {
        CLEAR_TEXELS | if all { CLEAR_PALETTE } else { 0 }
    }

    pub fn append_clear(&mut self, all: bool) -> bool {
        if self.count == MAX_DRAWS {
            return false;
        }
        let at = 1 + self.count * HEADER;
        self.batch.heads[at..at + HEADER].copy_from_slice(&[
            self.batch.count,
            0,
            0,
            0,
            0,
            Self::clear_flag(all),
            0,
            0,
        ]);
        self.count += 1;
        self.batch.heads[0] = self.count as u32;
        true
    }

    pub fn consume_clear(&mut self, all: bool) -> bool {
        if self.consumed == self.count
            || self.batch.heads[1 + self.consumed * HEADER + 5] != Self::clear_flag(all)
        {
            return false;
        }
        self.consumed += 1;
        true
    }

    /// Validate what the guest actually submitted before exposing its timing.
    pub fn consume(&mut self, draw: &mut Batch) -> bool {
        if self.consumed >= self.count || draw.kind != DRAW {
            return false;
        }
        let at = 1 + self.consumed * HEADER;
        let first = if self.consumed == 0 {
            0
        } else {
            self.batch.heads[at - HEADER]
        } as usize;
        let h = &self.batch.heads[at..at + HEADER];
        let rows = &self.batch.rows[first..h[0] as usize];
        if rows.len() != draw.count as usize
            || [h[1], h[2] & 3, h[3], h[4], h[5]]
                != [draw.mode, draw.mask, draw.window, draw.clut, draw.flags]
            || !rows.iter().zip(&draw.rows).all(|(a, b)| {
                a.address == b.address
                    && a.length == b.length
                    && a.base == b.base
                    && a.step == b.step
            })
        {
            return false;
        }
        draw.heads[8] = h[6] + h[7];
        self.consumed += 1;
        true
    }

    /// Each span carries its first texel, command and next span on the
    /// same physical row. Offsets are in guest issue order, including overdraw.
    pub fn prepare(&mut self) {
        self.batch.kind = PARALLEL_ORDERED;
        let (mut first, mut ordinal, mut epoch) = (0, 0u32, 0u32);
        let info = &mut self.batch.materials.indices;
        for command in 0..self.count {
            let at = 1 + command * HEADER;
            let end = self.batch.heads[at] as usize;
            if self.batch.heads[at + 5] & CLEAR_TEXELS != 0 {
                epoch += 1;
            }
            self.batch.heads[at + 2] = (self.batch.heads[at + 2] & 3) | (epoch << 16);
            self.batch.heads[at + 6] = 0;
            self.batch.heads[at + 7] = 0;
            for (index, row) in info[first..end]
                .iter_mut()
                .zip(&mut self.batch.rows[first..end])
            {
                *index = ordinal | ((command as u32) << 15);
                if self.batch.heads[at + 5] & TEXTURED != 0 {
                    ordinal += row.length;
                }
                row.transparent = 0;
            }
            first = end;
        }
        let mut heads = [0; 512];
        for r in (0..first).rev() {
            let head = &mut heads[(self.batch.rows[r].address >> 10) as usize];
            info[r] |= *head << 21;
            *head = r as u32 + 1;
        }
        let mut active = 0;
        for head in heads.into_iter().filter(|h| *h != 0) {
            info[ORDERED_HEADS + active] = head;
            active += 1;
        }
        self.batch.mask = active as u32;
        self.batch.window = ordinal;
        self.batch.mode = if ordinal >= 2048 {
            ordinal.div_ceil(512)
        } else {
            1
        };
        self.batch.color = epoch;
    }

    pub fn keep_consumed_prefix(&mut self) {
        self.count = self.consumed;
        self.batch.heads[0] = self.count as u32;
        self.batch.count = if self.count == 0 {
            0
        } else {
            self.batch.heads[1 + (self.count - 1) * HEADER]
        };
        self.batch.misses = 0;
    }
}

impl Batch {
    pub fn set_texture_rates(&mut self, rates: [u32; 8]) {
        self.heads[..8].copy_from_slice(&rates);
        self.heads[8] = 0;
    }

    pub fn set_texture_duration(&mut self, duration: u32) {
        self.heads[8] = duration;
    }

    pub fn texture_duration(&self) -> u64 {
        u64::from(self.heads[8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Span;

    #[test]
    fn receipts_require_matching_draws_and_preserve_cache_clear_order() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 2);
        draw.flags = TEXTURED;
        draw.push(Span::new(300 * 1024, 8));
        assert!(list.append(&draw));
        assert!(list.append_clear(false));
        assert!(list.append(&draw));
        list.prepare();
        assert_eq!(list.batch.materials.indices[0] >> 21, 2);
        assert_eq!(list.batch.materials.indices[ORDERED_HEADS], 1);
        assert_eq!(list.batch.window, 16);
        // A GPU duration can exceed 65535 fractional ticks.
        list.batch.heads[7] = 197000;
        list.batch.heads[8] = 128;
        draw.rows[0].base[3] ^= 1;
        assert!(!list.consume(&mut draw));
        draw.rows[0].base[3] ^= 1;
        assert!(list.consume(&mut draw));
        assert_eq!(draw.texture_duration(), 197128);
        assert!(!list.consume_clear(true));
        assert!(list.consume_clear(false));
        draw.mask ^= 1;
        assert!(!list.consume(&mut draw));
        list.keep_consumed_prefix();
        list.prepare();
        assert_eq!(list.len(), 2);
        assert_eq!(list.batch.count, 1);
        assert_eq!(list.batch.color, 1);
        assert_eq!(list.batch.materials.indices[0] >> 21, 0);
    }

    #[test]
    fn earlier_destination_and_wrapped_palette_reads_split_native_timing_lists() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 0);
        draw.push(Span::new(400 * 1024 + 16, 1));
        assert!(list.append(&draw));
        draw.begin(DRAW, 1 << 7, 0);
        draw.flags = TEXTURED;
        draw.clut = (400 << 6) | 63;
        draw.push(Span::new(350 * 1024, 1));
        assert!(!list.append(&draw));
        list.reset();
        assert!(list.append(&draw));
        draw.rows[0] = Span::new(400 * 1024 + 16, 2);
        assert!(!list.append(&draw));
    }

    #[test]
    fn large_texture_chunks_cover_each_full_row_once() {
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        for y in 300..370 {
            draw.push(Span::new(y * 1024, 1024));
        }
        let mut list = OrderedDraws::default();
        let mut start = 0;
        for end in [31, 62, 70] {
            assert_eq!(list.single_chunk(&draw, start), end);
            assert_eq!(list.batch.window as usize, (end - start) * 1024);
            for (i, row) in list.batch.rows[..end - start].iter().enumerate() {
                assert_eq!(row.address, draw.rows[start + i].address);
                assert_eq!(list.batch.materials.indices[i] & 0x7fff, (i * 1024) as u32);
            }
            start = end;
        }
        assert_eq!(start, draw.count as usize);
    }
}
