//! TEX1 selects filtering and the level of detail. MIPTBP1 and MIPTBP2
//! provide three 20-bit base/stride pairs each, in the units of TEX0.
use super::{
    Raster, Surface, Vertex,
    footprint::{Pages, texels},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Choice {
    pub level: u32,
    pub fraction: u32,
    pub linear: bool,
}

fn limit(tex1: u64) -> u32 {
    if matches!(tex1 >> 6 & 7, 2..=5) {
        (tex1 as u32 >> 2 & 7).min(6)
    } else {
        0
    }
}

impl Raster {
    /// TEX0 writes with MTBA set generate MIPTBP1. MIPTBP2 remains
    /// explicit. Count physical storage, so 24-bit and high-index
    /// formats advance by full words, including the shared bits.
    pub(super) fn auto_levels(&mut self, ctx: usize, tex: u64) {
        if self.regs[0x14 + ctx] & 512 == 0 {
            return;
        }
        let texture = Surface::texture(tex);
        let width = tex >> 26 & 15;
        let height = tex >> 30 & 15;
        // GS User's Manual §3.4.11. A 1,024-square base texture at
        // 32 bits already fills local memory, leaving no room for its mips.
        let max_width = match texture.format {
            0 | 1 | 27 | 36 | 44 => 9,
            2 | 10 | 19 | 20 => 10,
            _ => 0,
        };
        if !(5..=max_width).contains(&width) || height != width {
            // Do not guess a pitch for layouts outside this model.
            emu_common::probe::gap(
                "GS-TEX1-MTBA-layout",
                (width | height << 4 | u64::from(texture.format) << 8) as u32,
            );
            return;
        }
        let (w, h) = texture.block();
        let mut side = 1usize << width;
        let mut base = texture.base;
        let mut table = 0;
        for shift in [0, 20, 40] {
            base = (base + side.div_ceil(w) * side.div_ceil(h)) & 0x3fff;
            side /= 2;
            let stride = (side / 64).max(1);
            table |= ((base | stride << 14) as u64) << shift;
        }
        self.regs[0x34 + ctx] = table;
    }

    /// Genuinely variable filtering or an explicit lower-resolution texture.
    /// Keep draws using the same base-level filter on the regular path.
    #[inline]
    pub(super) fn uses_lod(&self, ctx: usize) -> bool {
        let t = self.regs[0x14 + ctx];
        let filter = t >> 6 & 7;
        limit(t) != 0 || (t & 1 == 0 && filter <= 5 && (t & 32 != 0) != matches!(filter, 1 | 4 | 5))
    }

    pub(super) fn choose(&self, ctx: usize, q: u32) -> Choice {
        let t = self.regs[0x14 + ctx];
        let bias = ((t >> 32) as i32) << 20 >> 20;
        let mut lod = bias as f32;
        // LCM determines whether to use Q, independently of the UV/ST selector.
        if t & 1 == 0 {
            let scale = 16 << (t >> 19 & 3);
            lod -= f32::from_bits(q).abs().log2() * scale as f32;
        }
        if lod < 0. {
            return Choice {
                level: 0,
                fraction: 0,
                linear: t & 32 != 0,
            };
        }
        let filter = t >> 6 & 7;
        let value = (lod as u32).min(limit(t) * 16);
        let blend = matches!(filter, 3 | 5);
        Choice {
            level: if blend { value >> 4 } else { (value + 8) >> 4 },
            fraction: if blend { value & 15 } else { 0 },
            linear: matches!(filter, 1 | 4 | 5),
        }
    }

    /// A sprite uses the second vertex's Q. For lines and triangles the
    /// interpolated Q stays between the endpoints. With a constant sign,
    /// the LOD is monotonic there. One common filter and level can be
    /// submitted using the existing single-texture draw record.
    pub(super) fn uniform_lod(
        &self,
        ctx: usize,
        kind: u64,
        vertices: &mut [Vertex],
    ) -> Option<Choice> {
        let q = vertices.last()?.stq[2];
        let choice = self.choose(ctx, q);
        if choice.fraction != 0 {
            return None;
        }
        if kind != 6 && self.regs[0x14 + ctx] & 1 == 0 {
            for v in vertices.iter() {
                let p = v.stq[2];
                if (p ^ q) >> 31 != 0
                    || !f32::from_bits(p).is_finite()
                    || (p != q && self.choose(ctx, p) != choice)
                {
                    return None;
                }
            }
        }
        if self.prim() & 256 != 0 && choice.level != 0 {
            // Keep interpolation before rounding. Only exact divisions
            // at both sprite endpoints commute with the integer step.
            let mask = (1 << choice.level) - 1;
            if kind != 0
                && (kind != 6 || vertices.iter().any(|v| v.uv.iter().any(|u| u & mask != 0)))
            {
                return None;
            }
            for vertex in vertices {
                vertex.uv = vertex.uv.map(|u| u >> choice.level);
            }
        }
        Some(choice)
    }

    /// A mip level changes the base, stride, size and coordinate limits.
    /// Keep the palette, texture format and combiner from TEX0.
    pub(super) fn level(&self, ctx: usize, n: u32) -> (u64, u64) {
        let tex = self.regs[6 + ctx];
        let clamp = self.regs[8 + ctx];
        if n == 0 {
            return (tex, clamp);
        }
        let index = (n - 1) as usize;
        let table = self.regs[0x34 + ctx + 2 * (index / 3)];
        let pair = table >> (20 * (index % 3)) & 0xfffff;
        let size = |shift: u32| ((tex >> shift) & 15).saturating_sub(u64::from(n));
        let next = (tex & !(0xfffff | 255 << 26)) | pair | (size(26) << 26) | (size(30) << 30);
        let mut limits = clamp & 15;
        for shift in [4, 14, 24, 34] {
            limits |= ((clamp >> shift & 1023) >> n) << shift;
        }
        (next, limits)
    }

    pub(super) fn lod_pages(&self, ctx: usize) -> Pages {
        // Q may change across the primitive. Cover all candidate levels,
        // without resolving the rest of VRAM or dropping palette hazards.
        let mut read = Pages::EMPTY;
        for n in 0..=limit(self.regs[0x14 + ctx]) {
            let (tex, clamp) = self.level(ctx, n);
            read.insert(Pages::rect(Surface::texture(tex), texels(tex, clamp, None)));
        }
        read
    }
}
