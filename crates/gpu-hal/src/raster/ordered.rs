//! One ordered dispatch carries several primitives and a receipt for each.
//! The PS1 cache, palette and VRAM advance between commands inside the shader.
//!
//! The material binding holds one span ordinal/command index per row and
//! sixteen words per command (six state words, two receipts, eight rates).
//! Row links use the span's otherwise unused transparency counter.
use super::{Batch, DRAW, Span, TEXTURED, VramTiles};

pub(super) const PARALLEL_ORDERED: u32 = 3;
const ROW_LIMIT: usize = 4096;
// The geometry kernel needs no per-line timing masks. Use the free scratch
// space for a wider texel ordinal while retaining the timing kernel layout.
const ORDINAL_BITS: u32 = if cfg!(feature = "geometry-timing") {
    16
} else {
    15
};
const TEXEL_LIMIT: u32 = 1 << ORDINAL_BITS;
const ANCHORS: usize = TEXEL_LIMIT as usize / 32;
#[cfg(any(feature = "vulkan", target_os = "ios"))]
pub(crate) const SCRATCH_BYTES: usize = if cfg!(feature = "geometry-timing") {
    // Palette entries and offsets, inputs, colors, two snapshot words per
    // texel and the first/last ordinals. The live cache holds the seed.
    (MAX_DRAWS * 257 + 4 * TEXEL_LIMIT as usize + 2 * 256) * 4
} else {
    (MAX_DRAWS * 257 + 65536 + 1024 * 256 + 64 * 256 + 1280) * 4
};
const MAX_DRAWS: usize = 2048;
const CLEAR_TEXELS: u32 = 1 << 30;
const CLEAR_PALETTE: u32 = 1 << 31;
pub(super) type Command = [u32; 16];
const _: () =
    assert!(MAX_DRAWS * size_of::<Command>() + ANCHORS * 4 <= size_of::<[super::Material; 256]>());

impl super::DrawMaterials {
    fn commands(&self) -> &[Command] {
        self.entries.as_flattened().as_chunks().0
    }

    fn commands_mut(&mut self) -> &mut [Command] {
        self.entries.as_flattened_mut().as_chunks_mut().0
    }
}

pub struct OrderedDraws {
    pub batch: Box<Batch>,
    pub consumed: usize,
    count: usize,
    pixels: u32,
    tag_columns: [[u32; 2]; 2],
    writes: VramTiles,
}

impl Default for OrderedDraws {
    fn default() -> Self {
        let mut list = Self {
            batch: Batch::new(),
            consumed: 0,
            count: 0,
            pixels: 0,
            tag_columns: [[0; 2]; 2],
            writes: VramTiles::default(),
        };
        list.reset();
        list
    }
}

impl OrderedDraws {
    pub fn reset(&mut self) {
        self.batch.begin(PARALLEL_ORDERED, 0, 0);
        self.batch.clut = 0;
        self.count = 0;
        self.pixels = 0;
        self.tag_columns = [[0; 2]; 2];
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
        if draw.kind != DRAW || self.count == MAX_DRAWS || end > ROW_LIMIT {
            return false;
        }
        let pixels = if cfg!(feature = "geometry-timing") && draw.flags & TEXTURED == 0 {
            0
        } else {
            draw.rows[..draw.count as usize]
                .iter()
                .map(|r| r.length)
                .sum()
        };
        if self.pixels + pixels >= TEXEL_LIMIT
            || (draw.flags & TEXTURED != 0
                && (draw.writes_texture_source() || self.writes.overlaps_source(draw)))
        {
            return false;
        }
        if cfg!(feature = "geometry-timing") && pixels != 0 {
            // Against 4-bit mapping only the low five tag bits and the VRAM
            // half can collide with the alternate mapping. One bit represents
            // every tag column the texture window could access on this page.
            let depth = ((draw.mode >> 7) & 3).min(2);
            let format = usize::from(depth != 0);
            let half = ((draw.mode >> 4) & 1) as usize;
            let page = draw.mode & 15;
            let columns = if depth == 0 {
                15u32.rotate_left(4 * page)
            } else {
                (if depth == 1 { 15u32 } else { 255u32 }).rotate_left(2 * page)
            };
            if self.tag_columns[half][1 - format] & columns != 0 {
                return false;
            }
            self.tag_columns[half][format] |= columns;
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
        for row in draw.rows[first..draw.count as usize].iter().take(ROW_LIMIT) {
            if pixels + row.length >= TEXEL_LIMIT {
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
        let h = &self.batch.materials.commands()[command];
        h[6] + h[7]
    }

    fn add_rows(&mut self, draw: &Batch, rows: &[Span], pixels: u32) {
        let first = self.batch.count as usize;
        let end = first + rows.len();
        self.pixels += pixels;
        let header = &mut self.batch.materials.commands_mut()[self.count];
        header[..8].copy_from_slice(&[
            end as u32,
            draw.mode,
            draw.mask,
            draw.window,
            draw.clut,
            draw.flags,
            0,
            0,
        ]);
        header[8..].copy_from_slice(&draw.heads[..8]);
        self.batch.rows[first..end].copy_from_slice(rows);
        self.batch.count = end as u32;
        self.count += 1;
        self.batch.clut = self.count as u32;
    }

    fn clear_flag(all: bool) -> u32 {
        CLEAR_TEXELS | if all { CLEAR_PALETTE } else { 0 }
    }

    pub fn append_clear(&mut self, all: bool) -> bool {
        if self.count == MAX_DRAWS {
            return false;
        }
        let h = &mut self.batch.materials.commands_mut()[self.count];
        h.fill(0);
        h[0] = self.batch.count;
        h[5] = Self::clear_flag(all);
        // A texel cache clear ends the lifetime of every earlier tag. VRAM
        // writes still precede later texture and palette reads in this list.
        if cfg!(feature = "geometry-timing") {
            self.tag_columns = [[0; 2]; 2];
        }
        self.count += 1;
        self.batch.clut = self.count as u32;
        true
    }

    pub fn consume_clear(&mut self, all: bool) -> bool {
        if self.consumed == self.count
            || self.batch.materials.commands()[self.consumed][5] != Self::clear_flag(all)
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
        let commands = self.batch.materials.commands();
        let first = if self.consumed == 0 {
            0
        } else {
            commands[self.consumed - 1][0]
        } as usize;
        let h = &commands[self.consumed];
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
        let mut prior_selector = None;
        let mut palette_head = 0u32;
        let mut representative = 0usize;
        let mut anchors = [0u32; ANCHORS];
        for command in 0..self.count {
            if cfg!(feature = "geometry-timing") {
                let header = self.batch.materials.commands()[command];
                let depth = (header[1] >> 7) & 3;
                let selector = (depth, header[4]);
                let clear = header[5] & CLEAR_PALETTE != 0;
                let indexed = header[5] & TEXTURED != 0 && depth < 2;
                if clear || (indexed && Some(selector) != prior_selector) {
                    if palette_head == 0 {
                        palette_head = command as u32 + 1;
                    } else {
                        self.batch.materials.commands_mut()[representative][9] = command as u32 + 1;
                    }
                    representative = command;
                    prior_selector = indexed.then_some(selector);
                }
            }
            let h = &mut self.batch.materials.commands_mut()[command];
            let end = h[0] as usize;
            if h[5] & CLEAR_TEXELS != 0 {
                epoch += 1;
            }
            h[2] = (h[2] & 3) | (epoch << 16);
            if cfg!(feature = "geometry-timing") {
                h[8] = representative as u32;
                h[9] = 0;
            }
            h[6] = 0;
            h[7] = 0;
            let textured = h[5] & TEXTURED != 0;
            for (offset, (index, row)) in self.batch.materials.indices[first..end]
                .iter_mut()
                .zip(&mut self.batch.rows[first..end])
                .enumerate()
            {
                *index = ordinal | ((command as u32) << ORDINAL_BITS);
                if textured {
                    let limit = ordinal + row.length;
                    if cfg!(feature = "geometry-timing") {
                        anchors[ordinal.div_ceil(32) as usize..limit.div_ceil(32) as usize]
                            .fill((first + offset) as u32);
                    }
                    ordinal = limit;
                }
                row.transparent = 0;
            }
            first = end;
        }
        let mut heads = [0; 512];
        for r in (0..first).rev() {
            let head = &mut heads[(self.batch.rows[r].address >> 10) as usize];
            self.batch.rows[r].transparent = *head;
            *head = r as u32 + 1;
        }
        let mut active = 0;
        for head in heads.into_iter().filter(|h| *h != 0) {
            self.batch.heads[active] = head;
            active += 1;
        }
        self.batch.mask = active as u32;
        self.batch.window = ordinal;
        if cfg!(feature = "geometry-timing") {
            self.batch.mode = palette_head;
            let base = self.count * 16;
            let n = ordinal.div_ceil(32) as usize;
            self.batch.materials.entries.as_flattened_mut()[base..base + n]
                .copy_from_slice(&anchors[..n]);
        } else {
            self.batch.mode = if ordinal >= 2048 {
                ordinal.div_ceil(512)
            } else {
                1
            };
        }
        self.batch.color = epoch;
    }

    pub fn keep_consumed_prefix(&mut self) {
        self.count = self.consumed;
        self.batch.clut = self.count as u32;
        self.batch.count = if self.count == 0 {
            0
        } else {
            self.batch.materials.commands()[self.count - 1][0]
        };
        self.batch.misses = 0;
    }
}

impl Batch {
    /// Preserve native command inputs while its GPU receipt is outstanding.
    pub fn copy_texture_command(&mut self, source: &Batch) {
        self.begin(DRAW, source.mode, source.mask);
        self.window = source.window;
        self.clut = source.clut;
        self.flags = source.flags;
        self.count = source.count;
        self.heads[..9].copy_from_slice(&source.heads[..9]);
        let rows = self.count as usize;
        self.rows[..rows].copy_from_slice(&source.rows[..rows]);
    }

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

    #[cfg(all(
        feature = "geometry-timing",
        any(feature = "vulkan", target_os = "ios")
    ))]
    #[test]
    fn shade_groups_cover_partial_rows_and_reserve_the_cache_tail() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        for rows in [0usize, 1, 3, 4, 5, 511, 512] {
            list.reset();
            draw.begin(DRAW, 0, 0);
            if rows == 0 {
                assert!(list.append_clear(false));
            } else {
                for y in 0..rows {
                    draw.push(Span::new(y * 1024 + 1, 31));
                    draw.push(Span::new(y * 1024 + 2, 1));
                }
                assert!(list.append(&draw));
            }
            list.prepare();
            let groups = list.batch.timing_groups().unwrap();
            assert_eq!(groups[3], (rows as u32).div_ceil(4) + 8);
            assert_eq!(list.batch.mask, rows as u32);
            for y in 0..rows {
                let first = (list.batch.heads[y] - 1) as usize;
                let second = (list.batch.rows[first].transparent - 1) as usize;
                assert_eq!(list.batch.rows[first].address as usize, y * 1024 + 1);
                assert_eq!(list.batch.rows[second].address as usize, y * 1024 + 2);
                assert_eq!(list.batch.rows[second].transparent, 0);
            }
        }
    }

    #[test]
    fn ordered_texels_fit_their_indices_and_last_anchor() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(400 * 1024, 1024));
        for _ in 1..TEXEL_LIMIT / 1024 {
            assert!(list.append(&draw));
        }
        assert!(!list.append(&draw));
        draw.rows[0].length = 1023;
        assert!(list.append(&draw));
        draw.rows[0].length = 1;
        assert!(!list.append(&draw));
        list.prepare();
        assert_eq!(list.batch.window, TEXEL_LIMIT - 1);
        let last = list.len() - 1;
        let meta = list.batch.materials.indices[last];
        assert_eq!(meta >> ORDINAL_BITS, last as u32);
        assert_eq!(meta & (TEXEL_LIMIT - 1), TEXEL_LIMIT - 1024);
        if cfg!(feature = "geometry-timing") {
            assert_eq!(
                list.batch.materials.entries.as_flattened()[list.len() * 16 + ANCHORS - 1],
                last as u32
            );
        }
    }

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
        assert_eq!(list.batch.rows[0].transparent, 2);
        assert_eq!(list.batch.heads[0], 1);
        assert_eq!(list.batch.window, 16);
        // A GPU duration can exceed 65535 fractional ticks.
        list.batch.materials.commands_mut()[0][6] = 197000;
        list.batch.materials.commands_mut()[0][7] = 128;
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
        assert_eq!(list.batch.rows[0].transparent, 0);
    }

    #[test]
    fn full_list_keeps_command_indices_row_links_and_receipts_distinct() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(400 * 1024, 1));
        for _ in 0..MAX_DRAWS {
            assert!(list.append(&draw));
        }
        assert!(!list.append_clear(true));
        assert!(!list.append(&draw));
        list.prepare();
        for i in 0..MAX_DRAWS {
            assert_eq!(
                list.batch.materials.indices[i],
                (i | i << ORDINAL_BITS) as u32
            );
            assert_eq!(
                list.batch.rows[i].transparent,
                if i + 1 == MAX_DRAWS { 0 } else { i as u32 + 2 }
            );
            list.batch.materials.commands_mut()[i][6] = i as u32 + 70000;
            assert!(list.consume(&mut draw));
            assert_eq!(draw.texture_duration(), i as u64 + 70000);
        }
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

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn cache_clear_separates_tag_aliases_but_preserves_vram_dependencies() {
        for clear_palette in [false, true] {
            let mut list = OrderedDraws::default();
            let mut draw = Batch::new();
            draw.begin(DRAW, 0, 0);
            draw.flags = TEXTURED;
            draw.push(Span::new(400 * 1024, 8));
            assert!(list.append(&draw));
            draw.mode = 1 << 7;
            assert!(!list.append(&draw));
            assert!(list.append_clear(clear_palette));

            // The new depth can reuse the same tags after the clear. A CLUT
            // read from the preceding draw's destination still needs a split.
            draw.rows[0].address = 350 * 1024;
            draw.clut = 400 << 6;
            assert!(!list.append(&draw));
            draw.clut = 0;
            assert!(list.append(&draw));
            draw.mode = 0;
            assert!(!list.append(&draw));

            list.prepare();
            let commands = list.batch.materials.commands();
            assert_eq!(commands[0][2] >> 16, 0);
            assert_eq!(commands[2][2] >> 16, 1);
            assert_eq!(list.batch.color, 1);
        }
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn palette_transitions_and_texel_workgroups_follow_draw_order() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(400 * 1024, 17));
        assert!(list.append(&draw));
        assert!(list.append(&draw));
        assert!(list.append_clear(true));
        assert!(list.append(&draw));
        draw.flags = 0;
        assert!(list.append(&draw));
        draw.flags = TEXTURED;
        draw.clut = 1;
        assert!(list.append(&draw));
        list.prepare();
        let headers = list.batch.materials.commands();
        assert_eq!(list.batch.mode, 1);
        assert_eq!(
            [headers[0][9], headers[2][9], headers[3][9], headers[5][9]],
            [3, 4, 6, 0]
        );
        assert_eq!(
            [headers[0][8], headers[1][8], headers[3][8], headers[5][8]],
            [0, 0, 3, 5]
        );
        // Four textured spans cover 68 texels. The untextured span occupies
        // row slot 3 and contributes no texture addresses.
        let start = 6 * 16;
        assert_eq!(
            &list.batch.materials.entries.as_flattened()[start..start + 3],
            &[0, 1, 4]
        );
        draw.mode = 1 << 7;
        assert!(!list.append(&draw)); // the two texture depths can alias one tag
        draw.mode |= 4;
        assert!(list.append(&draw)); // disjoint tag columns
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
        let capacity = (TEXEL_LIMIT as usize - 1) / 1024;
        while start < draw.count as usize {
            let end = (start + capacity).min(draw.count as usize);
            assert_eq!(list.single_chunk(&draw, start), end);
            assert_eq!(list.batch.window as usize, (end - start) * 1024);
            for (i, row) in list.batch.rows[..end - start].iter().enumerate() {
                assert_eq!(row.address, draw.rows[start + i].address);
                assert_eq!(
                    list.batch.materials.indices[i] & (TEXEL_LIMIT - 1),
                    (i * 1024) as u32
                );
            }
            start = end;
        }
        assert_eq!(start, draw.count as usize);
    }
}
