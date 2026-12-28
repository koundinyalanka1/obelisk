//! Select only the display sources needed for the current picture.
//! The guest registers, output dimensions and feedback circuit stay intact.
use super::{Raster, Surface};

pub(super) fn sources(pm: u32, first: u64, second: u64) -> u32 {
    if pm & 1 == 0 {
        return pm & 2;
    }
    let background = pm & 128 != 0;
    let fixed = pm & 32 != 0;
    let alpha = (pm >> 8) as u8;
    // Equal RGB values blend to themselves for every alpha. SLBG
    // replaces the second input even when the two descriptors match.
    if pm & 0x82 == 0 || !background && first == second || fixed && alpha == 255 {
        return 1;
    }
    // The high byte of a 24-bit circuit is zero after the VRAM read.
    if fixed && alpha == 0 || !fixed && Surface::display(first).format == 1 {
        return if background { 0 } else { 2 };
    }
    if background { pm & !2 } else { pm }
}

// PSMCT16 and PSMCT16S store columns x and x+8 in the two halves
// of a word for x in the first half of a 16-pixel block.
pub(super) fn paired(pm: u32, first: u64, second: u64) -> bool {
    let aligned = |d: u64| matches!(Surface::display(d).format, 2 | 10) && (d >> 32) & 15 == 0;
    pm & 3 != 0 && (pm & 1 == 0 || aligned(first)) && (pm & 2 == 0 || aligned(second))
}

impl Raster {
    #[inline(always)]
    fn read_columns(&self, d: u64, x: usize, y: usize) -> [u16; 16] {
        let x = x + ((d >> 32) as usize & 2047);
        let y = y + ((d >> 43) as usize & 2047);
        let word = Surface::display(d).address(x, y).0;
        // One address lookup per block row. The row begins at most
        // 50 words into its 64-word block, even on the last VRAM page.
        let src = &self.vram.as_slice().as_chunks::<2>().0[word * 2..][..28];
        [0, 2, 8, 10, 16, 18, 24, 26, 1, 3, 9, 11, 17, 19, 25, 27]
            .map(|i| u16::from_le_bytes(src[i]))
    }

    pub(super) fn scanout16(&self, row: &mut [u32], y: usize, pm: u32, a: u64, b: u64) {
        // A single circuit or two active circuits. The caller handles
        // background blends and partial rows with the scalar path.
        let first = if pm == 2 { b } else { a };
        for (block, dst) in row.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let p = self.read_columns(first, block * 16, y);
            if pm & 3 != 3 {
                *dst = p.map(|v| {
                    let v = u32::from(v);
                    0xff000000 | (v & 31) << 19 | (v & 992) << 6 | (v & 31744) >> 7
                });
                continue;
            }
            let q = self.read_columns(b, block * 16, y);
            for i in 0..16 {
                let alpha = if pm & 32 != 0 {
                    (pm >> 8) as u8
                } else {
                    (p[i] >> 8) as u8 & 128
                };
                dst[i] = blend16(p[i], q[i], alpha);
            }
        }
    }
}

// Keep R, G and B in separate 16-bit lanes. The largest numerator
// is 248 * 255. For this range (n + 1 + (n >> 8)) >> 8 gives the
// exact quotient by 255 without carrying into another lane.
#[inline]
fn blend16(a: u16, b: u16, alpha: u8) -> u32 {
    let lanes = |p: u16| {
        let p = u64::from(p);
        (p & 31) << 35 | (p & 992) << 14 | (p & 31744) >> 7
    };
    let alpha = u64::from(alpha);
    let n = lanes(a) * alpha + lanes(b) * (255 - alpha);
    let mask = 0xff00ff00ff;
    let c = ((n + 0x100010001 + ((n >> 8) & mask)) >> 8) & mask;
    0xff000000 | (c >> 16) as u32 & 0xff0000 | (c >> 8) as u32 & 0xff00 | c as u32 & 255
}

#[test]
fn packed_mix_matches_independent_channels() {
    for x in 0..32u16 {
        for y in 0..32u16 {
            let a = x | (31 - x) << 5 | ((19 * x) & 31) << 10;
            let b = y | (31 - y) << 5 | ((13 * y) & 31) << 10 | 0x8000;
            for alpha in 0..=255u32 {
                let component = |p: u16, shift: u32| u32::from(p >> shift & 31) * 8;
                let mix = |shift| {
                    (component(a, shift) * alpha + component(b, shift) * (255 - alpha)) / 255
                };
                assert_eq!(
                    blend16(a, b, alpha as u8),
                    0xff000000 | mix(0) << 16 | mix(5) << 8 | mix(10)
                );
            }
        }
    }
}
