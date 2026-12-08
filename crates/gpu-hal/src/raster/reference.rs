//! Independent host oracle for tests, benchmarks and the firmware bring-up example.
use super::color::{DITHER as MATRIX, PixelWriter, modulate, quantize};
use super::texture::{TextureCache, TexturePage};
use super::{Batch, COPY, DITHER, FILL, RAW, Rasterizer, SEMI, SPRITE, TEXTURED, X_MASK};

#[derive(Default)]
pub struct Reference {
    cache: TextureCache,
}

impl Reference {
    fn invalidate(&mut self, batch: &mut Batch) {
        match core::mem::take(&mut batch.reference_invalidation) {
            1 => self.cache.clear_texels(),
            2 => self.cache.clear(),
            _ => {}
        }
    }
}

impl Rasterizer for Reference {
    fn cache_state(
        &mut self,
        batch: &mut Batch,
        stream: &mut emu_common::state::Stream<'_>,
    ) -> emu_common::state::Result {
        self.invalidate(batch);
        self.cache.state(stream)
    }

    fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
        self.invalidate(batch);
        let writer = PixelWriter::new(batch.flags & SEMI != 0, batch.mode, batch.mask);
        let textured = batch.flags & TEXTURED != 0;
        let page = TexturePage::new(batch.mode, batch.window, batch.clut as u16);
        if textured {
            page.select_palette(vram, &mut self.cache);
        }
        for row in &mut batch.rows[..batch.count as usize] {
            let start = row.address as usize;
            let width = row.length as usize;
            let addr = |base: usize, i: usize| (base & !X_MASK) | ((base + i) & X_MASK);
            if batch.kind == FILL {
                let head = width.min(1024 - (start & X_MASK));
                vram[start..start + head].fill(batch.color as u16);
                let wrap = start & !X_MASK;
                vram[wrap..wrap + width - head].fill(batch.color as u16);
                continue;
            }
            if batch.kind == COPY {
                let mut scratch = [0u16; 128];
                for offset in (0..width).step_by(128) {
                    let chunk = &mut scratch[..128.min(width - offset)];
                    for (j, p) in chunk.iter_mut().enumerate() {
                        *p = vram[addr(row.base[0] as usize, offset + j)];
                    }
                    for (j, &p) in chunk.iter().enumerate() {
                        writer.store(&mut vram[addr(start, offset + j)], p, false);
                    }
                }
                continue;
            }
            if !textured && batch.flags & DITHER == 0 && row.step[..3] == [0; 3] {
                let rgb = core::array::from_fn(|i| row.base[i] >> 12);
                writer.solid_span(&mut vram[start..start + width], quantize(rgb, 0));
                continue;
            }
            let mut attrs = row.base;
            for i in 0..width {
                let at = start + i;
                let rgb = core::array::from_fn(|k| attrs[k] >> 12);
                let dither = if batch.flags & DITHER != 0 {
                    MATRIX[(at >> 10) & 3][at & 3]
                } else {
                    0
                };
                if textured {
                    let mut u = (attrs[3] >> 12) as u8;
                    if batch.flags & SPRITE != 0
                        && batch.mode & (1 << 12) == 0
                        && ((batch.flags >> 5) as usize ^ i) & 1 != 0
                        && u & page.last_texel_mask() == 0
                    {
                        u = u.wrapping_sub(1);
                    }
                    let texel = page.sample(vram, &mut self.cache, u, (attrs[4] >> 12) as u8);
                    if texel == 0 {
                        row.transparent += 1;
                    } else {
                        let color = if batch.flags & RAW != 0 {
                            texel
                        } else {
                            modulate(texel, rgb, dither)
                        };
                        writer.store(&mut vram[at], color, texel & 0x8000 != 0);
                    }
                } else {
                    writer.store(&mut vram[at], quantize(rgb, dither), true);
                }
                for (v, step) in attrs.iter_mut().zip(row.step) {
                    *v = v.wrapping_add(step);
                }
            }
        }
        let loads = self.cache.take_loads();
        batch.misses = loads.lines;
        batch.palette_entries = loads.clut_entries;
        true
    }
}
