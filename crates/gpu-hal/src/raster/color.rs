const STP: u16 = 0x8000;
pub(super) const DITHER: [[i32; 4]; 4] = [
    [-4, 0, -3, 1],
    [2, -2, 3, -1],
    [-3, 1, -4, 0],
    [3, -1, 2, -2],
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blend {
    Opaque,
    Average,
    Add,
    Subtract,
    AddQuarter,
}

#[derive(Clone, Copy)]
pub(super) struct PixelWriter {
    set: u16,
    check: u16,
    blend: Blend,
}

impl PixelWriter {
    pub(super) fn new(semi: bool, mode: u32, mask: u32) -> Self {
        Self {
            set: (mask as u16 & 1) << 15,
            check: ((mask as u16 >> 1) & 1) << 15,
            blend: if semi {
                [
                    Blend::Average,
                    Blend::Add,
                    Blend::Subtract,
                    Blend::AddQuarter,
                ][((mode >> 5) & 3) as usize]
            } else {
                Blend::Opaque
            },
        }
    }

    pub(super) fn solid_span(self, dst: &mut [u16], src: u16) {
        if self.check == 0 && self.blend == Blend::Opaque {
            dst.fill(src | self.set);
        } else {
            for p in dst {
                self.store(p, src, true);
            }
        }
    }

    // Untextured primitives always qualify for command blending. Textured
    // primitives qualify only when their original (possibly CLUT) color has STP.
    pub(super) fn store(self, dst: &mut u16, src: u16, blend_eligible: bool) {
        if *dst & self.check != 0 {
            return;
        }
        let value = if blend_eligible && self.blend != Blend::Opaque {
            let component = |shift: u32| {
                let b = (*dst >> shift) & 31;
                let f = (src >> shift) & 31;
                match self.blend {
                    Blend::Opaque => f,
                    Blend::Average => (b + f) >> 1,
                    Blend::Add => (b + f).min(31),
                    Blend::Subtract => b.saturating_sub(f),
                    Blend::AddQuarter => (b + (f >> 2)).min(31),
                }
            };
            (src & STP) | component(0) | (component(5) << 5) | (component(10) << 10)
        } else {
            src
        };
        *dst = value | self.set;
    }
}

pub(super) fn quantize(rgb: [i32; 3], dither: i32) -> u16 {
    let [r, g, b] = rgb.map(|c| ((c + dither).clamp(0, 255) >> 3) as u16);
    r | (g << 5) | (b << 10)
}

pub(super) fn modulate(texel: u16, color: [i32; 3], dither: i32) -> u16 {
    // Multiplying 5 by 8 bits leaves four fractional bits for the 8-bit
    // dither stage. Do not truncate to five bits before applying the matrix.
    let rgb = core::array::from_fn(|i| (i32::from((texel >> (5 * i)) & 31) * color[i]) >> 4);
    (texel & STP) | quantize(rgb, dither)
}
