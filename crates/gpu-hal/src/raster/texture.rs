#[derive(Default)]
pub(super) struct TextureLoads {
    pub lines: u32,
    pub clut_entries: u32,
}

use super::{Batch, SPRITE, VRAM_WIDTH, X_MASK, Y_MASK};

const LINES: usize = 256;
const INVALID: u16 = u16::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Depth {
    Four,
    Eight,
    Direct,
}

struct Palette {
    colors: [u16; 256],
    prefix_tag: u16,
    tail_tag: u16,
}

impl Palette {
    /// Loads the palette the selector names if it is not cached, returning
    /// how many entries were loaded.
    fn select(&mut self, vram: &[u16], selector: u16, depth: Depth) -> u32 {
        let len = match depth {
            // A tail miss refetches *both* lines, even on a prefix hit.
            Depth::Eight if self.tail_tag != selector => {
                self.tail_tag = selector;
                256
            }
            Depth::Four | Depth::Eight if self.prefix_tag != selector => 16,
            _ => return 0,
        };
        let x = usize::from(selector & 63) * 16;
        let base = usize::from(selector >> 6) * VRAM_WIDTH;
        let row = &vram[base..base + VRAM_WIDTH];
        let first = len.min(VRAM_WIDTH - x);
        self.colors[..first].copy_from_slice(&row[x..x + first]);
        self.colors[first..len].copy_from_slice(&row[..len - first]);
        self.prefix_tag = selector;
        len as u32
    }
}

pub(super) struct TextureCache {
    tags: [u16; LINES],
    words: [[u16; 4]; LINES],
    palette: Palette,
    /// Line fills and palette entries since the last [`TextureCache::take_loads`].
    loads: TextureLoads,
    stale_word: bool,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self {
            tags: [INVALID; LINES],
            words: [[0; 4]; LINES],
            palette: Palette {
                colors: [0; 256],
                prefix_tag: INVALID,
                tail_tag: INVALID,
            },
            loads: TextureLoads::default(),
            stale_word: false,
        }
    }
}

impl TextureCache {
    #[cfg(any(test, feature = "reference"))]
    pub(super) fn state(
        &mut self,
        stream: &mut emu_common::state::Stream<'_>,
    ) -> emu_common::state::Result {
        use emu_common::state::{InvalidState, State};
        let mut transfer = |word: &mut u16, tag: bool| {
            let mut wire = if tag && *word == INVALID {
                u32::MAX
            } else {
                u32::from(*word)
            };
            wire.state(stream)?;
            *word = if tag && wire == u32::MAX {
                INVALID
            } else {
                u16::try_from(wire).map_err(|_| InvalidState)?
            };
            Ok(())
        };
        for tag in &mut self.tags {
            transfer(tag, true)?;
        }
        for word in self.words.iter_mut().flatten() {
            transfer(word, false)?;
        }
        for color in &mut self.palette.colors {
            transfer(color, false)?;
        }
        transfer(&mut self.palette.prefix_tag, true)?;
        transfer(&mut self.palette.tail_tag, true)
    }

    #[cfg(any(test, feature = "reference"))]
    pub(super) fn clear(&mut self) {
        self.clear_texels();
        self.palette.prefix_tag = INVALID;
        self.palette.tail_tag = INVALID;
    }

    #[cfg(any(test, feature = "reference"))]
    pub(super) fn clear_texels(&mut self) {
        self.tags.fill(INVALID);
    }

    pub(super) fn take_loads(&mut self) -> TextureLoads {
        core::mem::take(&mut self.loads)
    }

    fn fetch_word<const FOUR_BIT: bool, const CHECK_VRAM: bool>(
        &mut self,
        vram: &[u16],
        x: usize,
        y: usize,
    ) -> u16 {
        let (line, tag) = if FOUR_BIT {
            (
                ((y & 63) << 2) | ((x & 15) >> 2),
                ((y >> 6) << 6) | (x >> 4),
            )
        } else {
            (
                ((y & 31) << 3) | ((x & 31) >> 2),
                ((y >> 5) << 5) | (x >> 5),
            )
        };
        let tag = tag as u16;
        if self.tags[line] != tag {
            let base = y * VRAM_WIDTH + (x & !3);
            self.words[line].copy_from_slice(&vram[base..base + 4]);
            self.tags[line] = tag;
            self.loads.lines += 1;
        }
        let word = self.words[line][x & 3];
        if CHECK_VRAM && word != vram[y * VRAM_WIDTH + x] {
            self.stale_word = true;
        }
        word
    }

    #[cfg(test)]
    fn fetch<const FOUR_BIT: bool>(&mut self, vram: &[u16], x: usize, y: usize) -> u16 {
        self.fetch_word::<FOUR_BIT, false>(vram, x, y)
    }
}

#[derive(Clone, Copy)]
pub(super) struct TexturePage {
    x: usize,
    y: usize,
    keep: [u8; 2],
    replace: [u8; 2],
    depth: Depth,
    clut: u16,
}

impl TexturePage {
    pub(super) fn span_u(self, mut u: u8, mode: u32, flags: u32, i: usize) -> u8 {
        if flags & SPRITE != 0
            && mode & (1 << 12) == 0
            && ((flags >> 5) as usize ^ i) & 1 != 0
            && u & self.last_texel_mask() == 0
        {
            u = u.wrapping_sub(1);
        }
        u
    }
    pub(super) fn last_texel_mask(self) -> u8 {
        // Each cache line holds four halfwords.
        match self.depth {
            Depth::Four => 15,
            Depth::Eight => 7,
            Depth::Direct => 3,
        }
    }

    pub(super) fn new(mode: u32, window: u32, clut: u16) -> Self {
        let field = |shift: u32| (((window >> shift) & 31) << 3) as u8;
        let mask = [field(0), field(5)];
        Self {
            x: (mode as usize & 15) * 64,
            y: ((mode as usize >> 4) & 1) * 256,
            keep: mask.map(|m| !m),
            replace: [field(10) & mask[0], field(15) & mask[1]],
            depth: match (mode >> 7) & 3 {
                0 => Depth::Four,
                1 => Depth::Eight,
                _ => Depth::Direct,
            },
            clut: clut & 0x7fff,
        }
    }

    /// Geometry prefix command words 11 and 12. Fold the fixed window
    /// bits into the page origin once per draw. They are disjoint from the
    /// retained bits, so summing the two parts also works across an X wrap.
    /// Leave bits 9..23 of the Y word for the list's cache and palette state.
    #[cfg(feature = "geometry-timing")]
    pub(super) fn shader_address(self) -> [u32; 2] {
        let shift = match self.depth {
            Depth::Four => 2,
            Depth::Eight => 1,
            Depth::Direct => 0,
        };
        let (x, y, _) = self.address(0, 0);
        [
            x as u32
                | (shift << 10)
                | (u32::from(self.last_texel_mask()) << 12)
                | ((u32::from(self.keep[0]) >> shift) << 16),
            y as u32 | (u32::from(self.keep[1]) << 24),
        ]
    }

    pub(super) fn select_palette(self, vram: &[u16], cache: &mut TextureCache) {
        cache.loads.clut_entries += cache.palette.select(vram, self.clut, self.depth);
    }

    #[cfg(any(test, feature = "reference"))]
    pub(super) fn sample(self, vram: &[u16], cache: &mut TextureCache, u: u8, v: u8) -> u16 {
        self.sample_word::<false>(vram, cache, u, v)
    }

    /// Physical VRAM word coordinates and the windowed U for index selection.
    pub(super) fn address(self, u: u8, v: u8) -> (usize, usize, usize) {
        let u = usize::from((u & self.keep[0]) | self.replace[0]);
        let y = (self.y + usize::from((v & self.keep[1]) | self.replace[1])) & Y_MASK;
        let offset = match self.depth {
            Depth::Four => u >> 2,
            Depth::Eight => u >> 1,
            Depth::Direct => u,
        };
        ((self.x + offset) & X_MASK, y, u)
    }

    fn sample_word<const CHECK_VRAM: bool>(
        self,
        vram: &[u16],
        cache: &mut TextureCache,
        u: u8,
        v: u8,
    ) -> u16 {
        let (x, y, u) = self.address(u, v);
        let index = match self.depth {
            Depth::Four => {
                let word = cache.fetch_word::<true, CHECK_VRAM>(vram, x, y);
                (word >> (4 * (u & 3))) & 15
            }
            Depth::Eight => {
                let word = cache.fetch_word::<false, CHECK_VRAM>(vram, x, y);
                (word >> (8 * (u & 1))) & 255
            }
            Depth::Direct => {
                return cache.fetch_word::<false, CHECK_VRAM>(vram, x, y);
            }
        };
        cache.palette.colors[usize::from(index)]
    }
}

/// Counts guest cache fills and transparent texels while native draws are
/// queued. Only the GPU writes pixels. The cache is reseeded at each group.
#[derive(Default)]
pub struct TextureTiming(TextureCache);

impl TextureTiming {
    pub fn begin(&mut self, batch: &Batch) {
        let cache = &mut self.0;
        for (dst, &src) in cache.tags.iter_mut().zip(&batch.tags) {
            *dst = src as u16;
        }
        for (dst, &src) in cache.words.iter_mut().flatten().zip(&batch.texels) {
            *dst = src as u16;
        }
        for (dst, &src) in cache.palette.colors.iter_mut().zip(&batch.palette) {
            *dst = src as u16;
        }
        cache.palette.prefix_tag = batch.prefix as u16;
        cache.palette.tail_tag = batch.tail as u16;
        cache.take_loads();
        cache.stale_word = false;
    }

    /// Direct GPU fetches can run concurrently only if each sampled word
    /// matched the guest cache. Even then the shader uses the cached palette.
    pub fn finish_parallel(&self, batch: &mut Batch) -> bool {
        if self.0.stale_word {
            return false;
        }
        let cache = &self.0;
        let tag = |v| if v == INVALID { u32::MAX } else { u32::from(v) };
        for (dst, &src) in batch.tags.iter_mut().zip(&cache.tags) {
            *dst = tag(src);
        }
        for (dst, &src) in batch.texels.iter_mut().zip(cache.words.iter().flatten()) {
            *dst = u32::from(src);
        }
        for (dst, &src) in batch.palette.iter_mut().zip(&cache.palette.colors) {
            *dst = u32::from(src);
        }
        batch.prefix = tag(cache.palette.prefix_tag);
        batch.tail = tag(cache.palette.tail_tag);
        true
    }

    pub fn measure(&mut self, vram: &[u16], batch: &mut Batch) {
        let page = TexturePage::new(batch.mode, batch.window, batch.clut as u16);
        page.select_palette(vram, &mut self.0);
        for row in &mut batch.rows[..batch.count as usize] {
            let (mut u, mut v) = (row.base[3], row.base[4]);
            row.transparent = 0;
            for i in 0..row.length as usize {
                let x = page.span_u((u >> 12) as u8, batch.mode, batch.flags, i);
                let texel = page.sample_word::<true>(vram, &mut self.0, x, (v >> 12) as u8);
                row.transparent += u32::from(texel == 0);
                u = u.wrapping_add(row.step[3]);
                v = v.wrapping_add(row.step[4]);
            }
        }
        let loads = self.0.take_loads();
        batch.misses = loads.lines;
        batch.palette_entries = loads.clut_entries;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VRAM_HEIGHT: usize = 512;

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn packed_window_matches_every_axis_mask_and_offset() {
        // The window axes are independent. Cover every mask/offset pair
        // and every coordinate on each, including two page origins.
        for depth in 0..4 {
            for base in [0, 31] {
                for mask in 0..32 {
                    for offset in 0..32 {
                        let window = mask | (mask << 5) | (offset << 10) | (offset << 15);
                        let page = TexturePage::new(base | (depth << 7), window, 0);
                        let [a, b] = page.shader_address();
                        let shift = (a >> 10) & 3;
                        for t in 0..256u32 {
                            let (x, y, u) = page.address(t as u8, t as u8);
                            assert_eq!((a + ((t >> shift) & (a >> 16))) & 1023, x as u32);
                            assert_eq!((b & 511) | (t & (b >> 24)), y as u32);
                            assert_eq!(t & 3, u as u32 & 3);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_miss_latches_four_words_and_only_a_conflicting_line_replaces_them() {
        let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        let base = 256 * VRAM_WIDTH + 512;
        ram[base..base + 4].copy_from_slice(&[0, 0x1234, 0x8000, 0x7fff]);
        assert_eq!(cache.fetch::<false>(&ram, 513, 256), 0x1234);
        ram[base..base + 4].fill(0x9876);
        for (x, y) in [(516, 256), (512, 257), (540, 287)] {
            cache.fetch::<false>(&ram, x, y);
        }
        for (x, expected) in [0, 0x1234, 0x8000, 0x7fff].into_iter().enumerate() {
            assert_eq!(cache.fetch::<false>(&ram, 512 + x, 256), expected);
        }
        for (x, y) in [(544, 256), (512, 288)] {
            assert_eq!(cache.fetch::<false>(&ram, x, y), 0);
            assert_eq!(cache.fetch::<false>(&ram, 512, 256), ram[base]);
            ram[base] ^= 0x5555;
        }
        cache.clear();
        assert_eq!(cache.fetch::<false>(&ram, 512, 256), ram[base]);
    }

    #[test]
    fn sparse_texture_window_replaces_only_selected_uv_bits_before_page_addition() {
        let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        let page = TexturePage::new(0x11f, 17 | (5 << 5) | (30 << 10) | (27 << 15), 0);
        ram[264 * VRAM_WIDTH + 64] = 0x1357;
        ram[479 * VRAM_WIDTH + 183] = 0xabcd;
        assert_eq!(page.sample(&ram, &mut cache, 0, 0), 0x1357);
        assert_eq!(page.sample(&ram, &mut cache, 255, 255), 0xabcd);
        let page = TexturePage::new(0x11f, 0, 0);
        ram[511 * VRAM_WIDTH] = 0x2468;
        ram[511 * VRAM_WIDTH + 1023] = 0xf00d;
        assert_eq!(page.sample(&ram, &mut cache, 63, 255), 0xf00d);
        assert_eq!(page.sample(&ram, &mut cache, 64, 255), 0x2468);
    }

    #[test]
    fn indexed_lanes_cross_words_and_clut_wrap_stays_on_its_row() {
        let mut ram = vec![0xdead; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        let row = &mut ram[300 * VRAM_WIDTH..301 * VRAM_WIDTH];
        for (i, dst) in row[1008..].iter_mut().enumerate() {
            *dst = 0x1000 + i as u16;
        }
        for (i, dst) in row[..240].iter_mut().enumerate() {
            *dst = 0x1010 + i as u16;
        }
        let base = 256 * VRAM_WIDTH + 960;
        ram[base..base + 2].copy_from_slice(&[0xf210, 0x345f]);
        let base = base + VRAM_WIDTH;
        ram[base..base + 4].copy_from_slice(&[0x100f, 0xff80, 0x0100, 0x0f02]);
        for (mode, v, indices) in [
            (0x01f, 0, [0, 1, 2, 15, 15, 5, 4, 3]),
            (0x09f, 1, [15, 16, 128, 255, 0, 1, 2, 15]),
        ] {
            let page = TexturePage::new(mode, 0, 0xcb3f);
            page.select_palette(&ram, &mut cache);
            for (u, index) in indices.into_iter().enumerate() {
                assert_eq!(page.sample(&ram, &mut cache, u as u8, v), 0x1000 + index);
            }
        }
    }

    #[test]
    fn indexed_window_replaces_texel_bits_before_packing_and_page_wrap() {
        let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        ram[12] = 0x4321;
        ram[217] = 0xabcd;
        // (u,v)=(3,0) becomes (131,16). Page origin is (960,256).
        ram[272 * VRAM_WIDTH + 992] = 0xc000;
        ram[272 * VRAM_WIDTH + 1] = 0xd900;
        let window = 16 | (2 << 5) | (16 << 10) | (2 << 15);
        for (mode, expected) in [(0x01f, 0x4321), (0x09f, 0xabcd)] {
            let page = TexturePage::new(mode, window, 0);
            page.select_palette(&ram, &mut cache);
            assert_eq!(page.sample(&ram, &mut cache, 3, 0), expected);
        }
    }

    #[test]
    fn four_bit_cache_lines_conflict_every_16_halfwords_or_64_rows() {
        let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        ram[0..4].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(cache.fetch::<true>(&ram, 0, 0), 1);
        ram[..4].fill(0x1234);
        for (x, y) in [(4, 0), (0, 1), (0, 32), (12, 63)] {
            cache.fetch::<true>(&ram, x, y);
        }
        assert_eq!(cache.fetch::<true>(&ram, 3, 0), 4);
        for (x, y) in [(16, 0), (0, 64)] {
            assert_eq!(cache.fetch::<true>(&ram, x, y), 0);
            assert_eq!(cache.fetch::<true>(&ram, 0, 0), ram[0]);
            ram[0] += 1;
        }
    }

    #[test]
    fn prefix_miss_retains_a_matching_tail_but_tail_miss_reloads_both() {
        let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
        let mut cache = TextureCache::default();
        ram[..256].fill(11);
        ram[VRAM_WIDTH..VRAM_WIDTH + 256].fill(22);
        let a8 = TexturePage::new(0x80, 0, 0);
        let b4 = TexturePage::new(0, 0, 64);
        let b8 = TexturePage::new(0x80, 0, 64);
        a8.select_palette(&ram, &mut cache);
        b4.select_palette(&ram, &mut cache);
        ram[..256].fill(33);
        a8.select_palette(&ram, &mut cache);
        assert_eq!(cache.palette.colors[..16], [33; 16]);
        assert_eq!(cache.palette.colors[16..], [11; 240]);
        b4.select_palette(&ram, &mut cache);
        ram[VRAM_WIDTH..VRAM_WIDTH + 256].fill(44);
        b8.select_palette(&ram, &mut cache);
        assert_eq!(cache.palette.colors, [44; 256]);
    }
}
