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

// First span and a bit for each subsequent span start in 32 covered texels.
// Bit zero is free because lane zero always belongs to the first span. It
// marks groups crossing gaps in the span array (empty or untextured spans).
pub(super) type Anchor = [u32; 2];
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference")
))]
pub(crate) const SCRATCH_BYTES: usize = if cfg!(feature = "geometry-timing") {
    (PALETTE_WORDS as usize + 2 * TEXEL_LIMIT as usize + 2 * SNAPSHOTS as usize + 2 * 256) * 4
} else {
    (MAX_DRAWS * 257 + 65536 + 1024 * 256 + 64 * 256 + 1280) * 4
};
const MAX_DRAWS: usize = 2048;
const PALETTE_WORDS: u32 = 8192;
const SNAPSHOTS: u32 = 4096;

fn palette_size(depth: u32) -> u32 {
    if depth == 0 { 8 } else { 128 }
}

#[cfg(feature = "geometry-timing")]
fn overlaps_page(columns: [u64; 2], mode: u32) -> bool {
    let (x, y, width) = Batch::texture_page(mode);
    columns[(y >> 8) as usize] & VramTiles::columns(x, width) != 0
}
// Geometry row indices are [shade flags:5 | command:11 | ordinal:16].
// Only the prefix and a blend that actually runs need the command header.
#[cfg(feature = "geometry-timing")]
const _: () = assert!(MAX_DRAWS == 1 << 11 && ORDINAL_BITS == 16);

fn row_command(command: usize, header: &Command) -> u32 {
    let index = (command as u32) << ORDINAL_BITS;
    if cfg!(feature = "geometry-timing") {
        use super::{DITHER, SEMI};
        // RAW and sprite addressing have already been applied by the prefix.
        // Keep the original bit positions for masks, semi-transparency and dither.
        let flags = header[5];
        let shade = (header[2] & 3) | (flags & (SEMI | DITHER)) | ((flags & TEXTURED) << 4);
        index | (shade << 27)
    } else {
        index
    }
}

const CLEAR_TEXELS: u32 = 1 << 30;
const CLEAR_PALETTE: u32 = 1 << 31;
pub(super) type Command = [u32; 16];
const _: () = assert!(
    MAX_DRAWS * size_of::<Command>() + (TEXEL_LIMIT as usize / 32) * size_of::<Anchor>()
        <= size_of::<[super::Material; 256]>()
);

// Only the geometry prefix reads word ten. Bits 0..5 keep the material
// flags, bit 6 selects a constant multiplier and bits 8..31 hold RGB.
// Keep the original flags for guest timing, palette clears and validation.
//
// Word twelve packs Y in bits 0..8, these four flags in 9..12, the
// palette offset in units of eight words in 13..22 and the retained V bits in 24..31. Match
// the flag positions in the prefix and shade shaders' LAST_SAMPLE tag.
#[cfg(feature = "geometry-timing")]
const INDEXED4: u32 = 1 << 9;
#[cfg(feature = "geometry-timing")]
const SNAPSHOT_LINE: u32 = 1 << 10;
#[cfg(feature = "geometry-timing")]
const INVALID: u32 = 1 << 11;
#[cfg(feature = "geometry-timing")]
const REFILL: u32 = 1 << 12;

#[cfg(feature = "geometry-timing")]
fn prefix_style(flags: u32, rows: &[Span]) -> u32 {
    use super::{DITHER, RAW};

    if flags & (TEXTURED | RAW) != TEXTURED || rows.is_empty() {
        return flags;
    }
    let first = &rows[0];
    if first.step[..3] != [0; 3]
        || rows[1..]
            .iter()
            .any(|r| r.step[..3] != [0; 3] || r.base[..3] != first.base[..3])
    {
        return flags;
    }
    let mut rgb = 0;
    for (channel, &value) in first.base[..3].iter().enumerate() {
        // Interpolated coordinates can fall outside the unsigned byte range.
        let Ok(byte) = u8::try_from(value >> 12) else {
            return flags;
        };
        rgb |= u32::from(byte) << (8 * channel);
    }
    if rgb == 0x80_80_80 && flags & DITHER == 0 {
        // (texel * 128) >> 7 is exact. Dithering can alter this identity.
        flags | RAW
    } else {
        flags | (1 << 6) | (rgb << 8)
    }
}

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
    // One past the last texel clear, or zero for a list without clears.
    #[cfg(feature = "geometry-timing")]
    last_clear_end: usize,
    pixels: u32,
    palette_words: u32,
    selector: Option<(u32, u32)>,
    #[cfg(feature = "geometry-timing")]
    snapshots: u32,
    tag_columns: [[u32; 2]; 2],
    writes: VramTiles,
}

impl Default for OrderedDraws {
    fn default() -> Self {
        let mut list = Self {
            batch: Batch::new(),
            consumed: 0,
            count: 0,
            #[cfg(feature = "geometry-timing")]
            last_clear_end: 0,
            pixels: 0,
            palette_words: 0,
            selector: None,
            #[cfg(feature = "geometry-timing")]
            snapshots: 0,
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
        #[cfg(feature = "geometry-timing")]
        {
            self.last_clear_end = 0;
            self.snapshots = 0;
        }
        self.pixels = 0;
        self.palette_words = 0;
        self.selector = None;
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

    /// The geometry renderer submits the full, verified list. Its hazard
    /// map already covers the destinations, including wrapped spans.
    #[cfg(feature = "geometry-timing")]
    pub fn written_tiles(&self) -> &VramTiles {
        &self.writes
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
        if self.pixels + pixels >= TEXEL_LIMIT {
            return false;
        }
        if draw.flags & TEXTURED != 0
            && (draw.writes_texture_source() || self.writes.overlaps_source(draw))
        {
            #[cfg(not(feature = "geometry-timing"))]
            return false;
            #[cfg(feature = "geometry-timing")]
            if self.writes.conflicts_with_samples(draw) {
                return false;
            }
        }
        let depth = (draw.mode >> 7) & 3;
        let selector = (depth, draw.clut);
        let transition = cfg!(feature = "geometry-timing")
            && depth < 2
            && draw.flags & TEXTURED != 0
            && self.selector != Some(selector);
        if transition && self.palette_words + palette_size(depth) > PALETTE_WORDS {
            return false;
        }
        #[cfg(feature = "geometry-timing")]
        {
            let tags = if pixels != 0 {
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
                Some((half, format, columns))
            } else {
                None
            };
            // A later destination can expose earlier texture pages. Check
            // the entire affected list before publishing any changes.
            let mut writes = self.writes.clone();
            writes.mark(draw);
            let columns = writes.written_columns();
            let mut needed = self.snapshots;
            if columns != self.writes.written_columns() {
                needed = self.batch.materials.commands()[..self.count]
                    .iter()
                    .filter(|h| h[5] & TEXTURED != 0 && overlaps_page(columns, h[1]))
                    .map(|h| h[14])
                    .sum();
            }
            // Earlier commands must fit even if this draw has just exposed
            // their pages. A large final command is different. The sample
            // test above already ruled out writes to its actual refill
            // lines, including its own writes. Charge the full page overlap
            // here to refuse any subsequent draw, but let prepare omit this
            // final snapshot. Clears alone cannot write VRAM.
            if needed > SNAPSHOTS {
                return false;
            }
            if overlaps_page(columns, draw.mode) {
                needed += pixels;
                if needed > SNAPSHOTS && pixels <= SNAPSHOTS {
                    return false;
                }
            }
            self.snapshots = needed;
            self.writes = writes;
            if let Some((half, format, columns)) = tags {
                self.tag_columns[half][format] |= columns;
            }
        }
        if transition {
            self.palette_words += palette_size(depth);
            self.selector = Some(selector);
        }
        #[cfg(not(feature = "geometry-timing"))]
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
        let snapshot = cfg!(feature = "geometry-timing")
            && draw.flags & TEXTURED != 0
            && draw.writes_texture_source();
        for row in draw.rows[first..draw.count as usize].iter().take(ROW_LIMIT) {
            if pixels + row.length >= TEXEL_LIMIT || (snapshot && pixels + row.length > SNAPSHOTS) {
                break;
            }
            pixels += row.length;
            end += 1;
        }
        self.add_rows(draw, &draw.rows[first..end], pixels);
        // Standalone chunks bypass append. Mark this chunk only.
        #[cfg(feature = "geometry-timing")]
        self.writes.mark(&self.batch);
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
        #[cfg(feature = "geometry-timing")]
        {
            header[14] = pixels;
        }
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
        if all {
            self.selector = None;
        }
        // A texel cache clear ends the lifetime of every earlier tag. VRAM
        // writes still precede later texture and palette reads in this list.
        #[cfg(feature = "geometry-timing")]
        {
            self.last_clear_end = self.count + 1;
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
        #[cfg(feature = "geometry-timing")]
        let (mut palette, mut next_palette, mut snapshot) = (0u32, 0u32, 0u32);
        // Every covered block has exactly one first texel. Write its row
        // directly after the command headers, without clearing or copying
        // a full scratch table for small lists.
        let (headers, anchors) = self
            .batch
            .materials
            .entries
            .as_flattened_mut()
            .split_at_mut(self.count * 16);
        let headers = headers.as_chunks_mut::<16>().0;
        let anchors = anchors.as_chunks_mut::<2>().0;
        // Later destinations can overwrite earlier texture sources, even
        // across cache clears. Include the entire list, not just its prefix.
        #[cfg(feature = "geometry-timing")]
        let writes = self.writes.written_columns();
        let mut next_span = 0;
        for command in 0..self.count {
            if cfg!(feature = "geometry-timing") {
                let header = &headers[command];
                let depth = (header[1] >> 7) & 3;
                let selector = (depth, header[4]);
                let clear = header[5] & CLEAR_PALETTE != 0;
                let indexed = header[5] & TEXTURED != 0 && depth < 2;
                if clear || (indexed && Some(selector) != prior_selector) {
                    if palette_head == 0 {
                        palette_head = command as u32 + 1;
                    } else {
                        headers[representative][9] = command as u32 + 1;
                    }
                    #[cfg(feature = "geometry-timing")]
                    if indexed {
                        palette = next_palette;
                        next_palette += palette_size(depth);
                        debug_assert!(next_palette <= PALETTE_WORDS);
                    }
                    representative = command;
                    prior_selector = indexed.then_some(selector);
                }
            }
            let h = &mut headers[command];
            let end = h[0] as usize;
            if h[5] & CLEAR_TEXELS != 0 {
                epoch += 1;
            }
            if cfg!(feature = "geometry-timing") {
                h[9] = 0;
            } else {
                h[2] = (h[2] & 3) | (epoch << 16);
            }
            let textured = h[5] & TEXTURED != 0;
            #[cfg(feature = "geometry-timing")]
            {
                h[10] = prefix_style(h[5], &self.batch.rows[first..end]);
                if textured {
                    // The prefix needs the odd-lane sprite correction only
                    // for non-flipped sprites. Preserve the guest flags in h[5].
                    if h[1] & (1 << 12) != 0 {
                        h[10] &= !super::SPRITE;
                    }
                    let page = super::texture::TexturePage::new(h[1], h[3], h[4] as u16);
                    [h[11], h[12]] = page.shader_address();
                    // A later clear invalidates the outgoing tag but the
                    // data still has to survive for a save state. After a
                    // preceding clear the incoming line cannot be reused.
                    h[12] |= (palette / 8) << 13;
                    if h[1] & (3 << 7) == 0 {
                        h[12] |= INDEXED4;
                    }
                    if command < self.last_clear_end {
                        h[12] |= INVALID;
                    }
                    if epoch != 0 {
                        h[12] |= REFILL;
                    }
                    if h[14] <= SNAPSHOTS && overlaps_page(writes, h[1]) {
                        h[12] |= SNAPSHOT_LINE;
                        h[13] = snapshot.wrapping_sub(ordinal);
                        snapshot += h[14];
                        debug_assert!(snapshot <= SNAPSHOTS);
                    }
                }
            }
            h[6] = 0;
            h[7] = 0;
            let command_bits = row_command(command, h);
            for (offset, (index, row)) in self.batch.materials.indices[first..end]
                .iter_mut()
                .zip(&self.batch.rows[first..end])
                .enumerate()
            {
                *index = ordinal | command_bits;
                if textured {
                    let limit = ordinal + row.length;
                    if cfg!(feature = "geometry-timing") && row.length != 0 {
                        let span = (first + offset) as u32;
                        if ordinal & 31 != 0 {
                            let starts = &mut anchors[(ordinal / 32) as usize][1];
                            *starts |= if span == next_span {
                                1 << (ordinal & 31)
                            } else {
                                1
                            };
                        }
                        anchors[ordinal.div_ceil(32) as usize..limit.div_ceil(32) as usize]
                            .fill([span, 0]);
                        next_span = span + 1;
                    }
                    ordinal = limit;
                }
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
        #[cfg(feature = "geometry-timing")]
        {
            if self.last_clear_end > self.count {
                self.last_clear_end = self.batch.materials.commands()[..self.count]
                    .iter()
                    .rposition(|h| h[5] & CLEAR_TEXELS != 0)
                    .map_or(0, |i| i + 1);
            }
            self.writes = VramTiles::default();
            self.writes.mark(&self.batch);
        }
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
        any(
            feature = "vulkan",
            target_os = "ios",
            all(target_os = "macos", feature = "reference")
        )
    ))]
    #[test]
    fn shade_groups_cover_partial_rows_and_preserve_cache_operations() {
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
            if rows == 0 {
                assert_eq!(groups, [8, 0, 0, 8]); // standalone texel clear
            } else {
                assert_eq!(groups, [0, 0, 0, (rows as u32).div_ceil(4)]);
                assert!(list.append_clear(true));
                list.prepare();
                assert_eq!(
                    list.batch.timing_groups().unwrap(),
                    [9, 0, 0, (rows as u32).div_ceil(4) + 8]
                );
            }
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
        assert_eq!((meta >> ORDINAL_BITS) & 2047, last as u32);
        assert_eq!(meta & (TEXEL_LIMIT - 1), TEXEL_LIMIT - 1024);
        if cfg!(feature = "geometry-timing") {
            assert_eq!(
                list.batch.materials.entries.as_flattened()
                    [list.len() * 16 + 2 * ((TEXEL_LIMIT as usize / 32) - 1)],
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

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn cache_snapshot_includes_later_writes_across_clears_and_wrap() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        for half in [0, 1] {
            for depth in 0..4 {
                let mode = 15 | (half << 4) | (depth << 7);
                let width = 64 << depth.min(2);
                // Page 15 starts at 960. All but 4-bit wrap past 1023.
                let next = width - 64;
                for (x, y, overlap) in [
                    (960, half * 256, true),
                    ((next + 1023) % 1024, half * 256 + 255, true),
                    (next, half * 256, false),
                    (959, half * 256, false),
                    (960, (1 - half) * 256, false),
                ] {
                    list.reset();
                    draw.begin(DRAW, mode, 0);
                    draw.flags = TEXTURED;
                    draw.push(Span::new(500, 3));
                    assert!(list.append(&draw));
                    assert!(list.append_clear(true));
                    draw.begin(DRAW, 0, 0);
                    draw.push(Span::new((y * 1024 + x) as usize, 1));
                    assert!(list.append(&draw));
                    list.prepare();
                    let h = list.batch.materials.commands();
                    assert_eq!(h[0][12] & SNAPSHOT_LINE != 0, overlap);
                    assert_eq!(h[0][5], TEXTURED);
                    assert_eq!(h[2][12] & SNAPSHOT_LINE, 0);
                    list.consumed = 2;
                    list.keep_consumed_prefix();
                    list.prepare();
                    assert_eq!(list.batch.materials.commands()[0][12] & SNAPSHOT_LINE, 0);
                }
            }
        }
        list.reset();
        draw.begin(DRAW, 15 | (1 << 8), 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(0, 1));
        // U=0 reads x=960, disjoint from the wrapped destination at zero.
        assert!(list.append(&draw));
        list.prepare();
        assert_ne!(list.batch.materials.commands()[0][12] & SNAPSHOT_LINE, 0);
        list.reset();
        // U=64 wraps onto the destination. Keep real feedback serial.
        draw.rows[0].base[3] = 64 << 12;
        assert!(!list.append(&draw));
        assert_eq!(list.single_chunk(&draw, 0), 1);
        assert_ne!(list.batch.materials.commands()[0][12] & SNAPSHOT_LINE, 0);
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn prepared_windows_match_page_address_and_sprite_correction() {
        use crate::raster::{RAW, SPRITE, texture::TexturePage};
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        for depth in 0..4 {
            for flip in [0, 1 << 12] {
                for phase in [0, 1 << 5] {
                    for window in [0, 0xfffff, 0x55355, 0xbaaca, 0xf83e0, 0x077de] {
                        // The page at X=960 wraps horizontally at both
                        // 8-bit and direct color depths. V starts at row 256.
                        let mode = 31 | depth << 7 | flip;
                        let flags = TEXTURED | RAW | SPRITE | phase;
                        let page = TexturePage::new(mode, window, 0);
                        draw.begin(DRAW, mode, 0);
                        draw.flags = flags;
                        draw.window = window;
                        // Keep the destination outside the CLUT at row zero.
                        draw.push(Span::new(128 * 1024, 32));
                        list.reset();
                        assert!(list.append(&draw));
                        list.prepare();
                        let h = list.batch.materials.commands()[0];
                        assert_eq!([h[1], h[3], h[5]], [mode, window, flags]);
                        let shift = (h[11] >> 10) & 3;
                        assert_eq!(shift, 2 - depth.min(2));
                        for i in 0..2 {
                            for u in 0..256u32 {
                                let v = 255 - u;
                                let mut raw = u;
                                if h[10] & SPRITE != 0
                                    && ((h[10] >> 5) ^ i) & 1 != 0
                                    && raw & ((h[11] >> 12) & 15) == 0
                                {
                                    raw = raw.wrapping_sub(1);
                                }
                                let x = (h[11] + ((raw >> shift) & (h[11] >> 16))) & 1023;
                                let y = (h[12] & 511) | (v & (h[12] >> 24));
                                let corrected = page.span_u(u as u8, mode, flags, i as usize);
                                let (px, py, index) = page.address(corrected, v as u8);
                                assert_eq!(
                                    (x, y, raw & 3),
                                    (px as u32, py as u32, index as u32 & 3)
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn constant_texture_color_requires_uniform_rows_and_respects_dither() {
        use crate::raster::{DITHER, RAW, SEMI, SPRITE};
        let mut draw = Batch::new();
        let mut list = OrderedDraws::default();
        draw.begin(DRAW, 1 << 8, 0);
        let flags = TEXTURED | SEMI | SPRITE | (1 << 5);
        draw.flags = flags;
        for y in 400..402 {
            let mut row = Span::new(y * 1024, 8);
            row.base[..3].fill(128 << 12);
            row.step[3] = 4096;
            draw.push(row);
        }
        assert!(list.append(&draw));
        draw.flags |= DITHER;
        assert!(list.append(&draw));
        draw.rows[1].step[0] = 1;
        assert!(list.append(&draw));
        list.prepare();
        let h = list.batch.materials.commands();
        assert_eq!(h[0][5], flags);
        assert_eq!(h[0][10], flags | RAW);
        assert_eq!(h[1][10], flags | DITHER | 64 | 0x8080_8000);
        assert_eq!(h[2][10], flags | DITHER);
        let rows = &mut draw.rows[..2];
        rows[1].step[0] = 0;
        rows[1].base[2] += 4096;
        assert_eq!(prefix_style(flags, rows), flags);
        rows[0].base[..3].copy_from_slice(&[0, 1 << 12, 255 << 12]);
        assert_eq!(prefix_style(flags, &rows[..1]), flags | 64 | 0xff01_0000);
        for invalid in [-1, 256 << 12] {
            rows[0].base[1] = invalid;
            assert_eq!(prefix_style(flags, &rows[..1]), flags);
        }
        assert_eq!(prefix_style(flags, &[]), flags);
        assert_eq!(prefix_style(flags | RAW, rows), flags | RAW);
    }

    #[test]
    fn row_command_keeps_shading_independent_of_texture_flags_and_clear_epochs() {
        use crate::raster::{DITHER, RAW, SEMI, SPRITE};

        for flags in 0..64 {
            for mask in 0..4 {
                for epoch in [0, 1, MAX_DRAWS as u32 - 1] {
                    let mut h = [0; 16];
                    h[2] = mask | (epoch << 16);
                    h[5] = flags;
                    let value = row_command(MAX_DRAWS - 1, &h) | (TEXEL_LIMIT - 1);
                    assert_eq!(value & (TEXEL_LIMIT - 1), TEXEL_LIMIT - 1);
                    if cfg!(feature = "geometry-timing") {
                        assert_eq!((value >> 16) & 2047, MAX_DRAWS as u32 - 1);
                        let shade = value >> 27;
                        assert_eq!(shade & 3, mask);
                        assert_eq!(shade & 4 != 0, flags & SEMI != 0);
                        assert_eq!(shade & 8 != 0, flags & DITHER != 0);
                        assert_eq!(shade & 16 != 0, flags & TEXTURED != 0);
                    } else {
                        assert_eq!(value >> ORDINAL_BITS, MAX_DRAWS as u32 - 1);
                    }
                    h[5] ^= RAW | SPRITE;
                    assert_eq!(row_command(MAX_DRAWS - 1, &h) | (TEXEL_LIMIT - 1), value);
                }
            }
        }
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
                    | if cfg!(feature = "geometry-timing") {
                        1 << 31
                    } else {
                        0
                    }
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
            let flags = INDEXED4 | INVALID | REFILL;
            assert_eq!(commands[0][12] & flags, INDEXED4 | INVALID);
            assert_eq!(commands[2][12] & flags, REFILL);
            assert_eq!(list.batch.color, 1);
        }
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn texture_tags_follow_clears_after_truncation_and_reuse() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 0, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(400 * 1024, 8));
        for i in 0..3 {
            assert!(list.append(&draw));
            if i < 2 {
                assert!(list.append_clear(i == 1));
            }
        }
        for (keep, expected) in [
            (5, [INVALID, INVALID | REFILL, REFILL]),
            (3, [INVALID, REFILL, 0]),
            (1, [0, 0, 0]),
        ] {
            list.consumed = keep;
            list.keep_consumed_prefix();
            list.prepare();
            let headers = list.batch.materials.commands();
            for i in (0..keep).step_by(2) {
                assert_eq!(headers[i][12] & 0x1e00, INDEXED4 | expected[i / 2]);
            }
            assert_eq!(list.batch.color, keep as u32 / 2);
        }
        assert!(list.append_clear(false));
        list.reset();
        assert!(list.append(&draw));
        list.prepare();
        assert_eq!(list.batch.materials.commands()[0][12] & 0x1e00, INDEXED4);
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn bounded_arenas_split_before_palette_or_late_snapshot_overflow() {
        for (mode, capacity) in [(0, 1024), (1 << 7, 64)] {
            let mut list = OrderedDraws::default();
            let mut draw = Batch::new();
            draw.begin(DRAW, mode, 0);
            draw.flags = TEXTURED;
            for i in 0..capacity {
                draw.clut = i;
                assert!(list.append(&draw));
            }
            assert!(list.append(&draw));
            draw.clut += 1;
            assert!(!list.append(&draw));
            list.prepare();
            let last = list.batch.materials.commands()[capacity as usize][12];
            assert_eq!((last >> 13) & 1023, 1024 - palette_size(mode >> 7) / 8);
            assert_eq!(last >> 24, 255);
        }
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        for y in 300..305 {
            draw.push(Span::new(y * 1024, 1024));
        }
        assert!(list.append(&draw));
        draw.begin(DRAW, 0, 0);
        draw.push(Span::new(0, 1));
        assert!(!list.append(&draw));
        list.prepare();
        assert_eq!(list.batch.materials.commands()[0][12] & SNAPSHOT_LINE, 0);
        assert_eq!(list.len(), 1);
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn oversized_final_draw_requires_disjoint_refill_lines_and_seals_the_list() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        // All 5,120 reads target the first cache line of row zero.
        for y in 16..21 {
            draw.push(Span::new(y * 1024, 1024));
        }
        assert!(draw.writes_texture_source());
        assert!(list.append(&draw));
        assert!(list.append_clear(true));
        draw.rows[0].address = 0;
        assert!(!list.append(&draw));
        draw.flags = 0;
        assert!(!list.append(&draw));
        list.prepare();
        assert_eq!(list.batch.materials.commands()[0][12] & SNAPSHOT_LINE, 0);
        list.reset();
        draw.flags = TEXTURED;
        assert!(!list.append(&draw));
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn last_palette_command_keeps_the_address_and_tag_bits_separate() {
        let mut list = OrderedDraws::default();
        for _ in 1..MAX_DRAWS {
            assert!(list.append_clear(true));
        }
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 4, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(128 * 1024, 1));
        assert!(list.append(&draw));
        assert!(!list.append_clear(true));
        list.prepare();
        let packed = list.batch.materials.commands()[MAX_DRAWS - 1][12];
        assert_eq!(packed & 511, 256);
        assert_eq!(packed & 0x1e00, REFILL | INDEXED4);
        assert_eq!((packed >> 13) & 2047, 0);
        assert_eq!(packed >> 24, 255);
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
            [0, 1, 3, 5].map(|i| (headers[i][12] >> 13) & 2047),
            [0, 0, 1, 2]
        );
        // Four textured spans cover 68 texels. The untextured span occupies
        // row slot 3 and contributes no texture addresses.
        let start = 6 * 16;
        assert_eq!(
            &list.batch.materials.entries.as_flattened()[start..start + 6],
            &[0, 1 << 17, 1, (1 << 2) | 1, 4, 0]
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
    #[cfg(feature = "geometry-timing")]
    #[test]
    fn submitted_tiles_and_anchors_cover_only_live_rows_after_reuse() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        let check = |list: &OrderedDraws| {
            let mut expected = VramTiles::default();
            expected.mark(&list.batch);
            let mut got = VramTiles::default();
            got.merge(list.written_tiles());
            for band in 0..32 {
                for column in 0..64 {
                    let take = |tiles: &mut VramTiles| {
                        tiles
                            .take_upload_tiles(band * 16384, column * 16, 16)
                            .is_some()
                    };
                    assert_eq!(take(&mut got), take(&mut expected));
                }
            }
            let anchors = &list.batch.materials.entries.as_flattened()[list.len() * 16..];
            let mut texel = 0;
            for (i, row) in list.batch.rows[..list.batch.count as usize]
                .iter()
                .enumerate()
            {
                for n in texel..texel + row.length {
                    if n % 32 == 0 {
                        assert_eq!(anchors[2 * (n as usize / 32)], i as u32);
                    }
                }
                texel += row.length;
            }
        };
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        for (i, len) in [1, 31, 0, 33, 1, 65].into_iter().enumerate() {
            draw.push(Span::new((400 + i) * 1024, len));
        }
        assert!(list.append(&draw));
        assert!(list.append_clear(true));
        list.prepare();
        check(&list);
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        for y in 300..370 {
            draw.push(Span::new(y * 1024, 1024));
        }
        let first = list.single_chunk(&draw, 0);
        check(&list);
        assert_eq!(list.single_chunk(&draw, first), 70);
        check(&list);
        list.reset();
        assert!(list.written_tiles().is_empty());
    }
    #[cfg(feature = "geometry-timing")]
    #[test]
    fn row_masks_recover_every_texel_across_dense_spans_gaps_and_reuse() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        for split in [false, true, false] {
            list.reset();
            let mut expected = Vec::new();
            for i in 0..160 {
                let textured = !(split && matches!(i, 7 | 9 | 33 | 54));
                let length = match i {
                    17 if split => 0,
                    66 => 1024,
                    67 => 33,
                    68.. => (i * 23) % 59 + 1,
                    _ => 1,
                };
                draw.begin(DRAW, 1 << 8, 0);
                if textured {
                    draw.flags = TEXTURED;
                    expected.extend(std::iter::repeat_n(i, length));
                }
                draw.push(Span::new(400 * 1024, length));
                assert!(list.append(&draw));
            }
            list.prepare();
            let batch = &list.batch;
            let base = list.len() * 16;
            let anchors = batch.materials.entries.as_flattened()[base..]
                .as_chunks::<2>()
                .0;
            assert_eq!(batch.window as usize, expected.len());
            assert_eq!(anchors[0][1] & 1, u32::from(split));
            if !split {
                assert_eq!(anchors[0][1], 0xffff_fffe);
            }
            for (ord, &idx) in expected.iter().enumerate() {
                let [first, starts] = anchors[ord / 32];
                let mut row = first as usize;
                if starts & 1 == 0 {
                    row += (starts & (u32::MAX >> (31 - ord % 32))).count_ones() as usize;
                } else {
                    let mut end = if ord / 32 + 1 < expected.len().div_ceil(32) {
                        anchors[ord / 32 + 1][0] as usize + 1
                    } else {
                        batch.count as usize
                    };
                    while row + 1 < end {
                        let m = (row + end) / 2;
                        if (batch.materials.indices[m] & (TEXEL_LIMIT - 1)) <= ord as u32 {
                            row = m;
                        } else {
                            end = m;
                        }
                    }
                }
                assert_eq!(row, idx, "ordinal {ord}");
            }
            #[cfg(any(
                feature = "vulkan",
                target_os = "ios",
                all(target_os = "macos", feature = "reference")
            ))]
            assert_eq!(
                batch.uploads()[2][1],
                base * 4 + expected.len().div_ceil(32) * size_of::<Anchor>()
            );
        }
    }
}
