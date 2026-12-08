//! Fixed-point inverse transform with the matrix programmed by the guest.
pub(super) const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

pub(super) fn idct(coeff: &[i32; 64], scale: &[i16; 64]) -> [i32; 64] {
    fn pass(src: &[i32; 64], scale: &[i16; 64]) -> [i32; 64] {
        let mut result = [0; 64];
        for y in 0..8 {
            for x in 0..8 {
                let mut sum = 0i64;
                for k in 0..8 {
                    sum += i64::from(src[y + 8 * k]) * i64::from(scale[x + 8 * k]);
                }
                result[8 * y + x] = ((sum + 0xfff) >> 13) as i32;
            }
        }
        result
    }
    pass(&pass(coeff, scale), scale)
}

pub(super) fn pack(
    flags: u32,
    tile: usize,
    y: &[i32; 64],
    chroma: &[[i32; 64]; 2],
    out: &mut [u32; 48],
) -> usize {
    let depth = (flags >> 25) & 3;
    let bias = if flags & (1 << 24) == 0 { 128 } else { 0 };
    let byte = |v: i32| (v.clamp(-128, 127) as u8) ^ bias;
    out.fill(0);
    for (i, &luma) in y.iter().enumerate() {
        let luma = (luma << 23) >> 23;
        if depth < 2 {
            let sample = u32::from(byte(luma));
            if depth == 0 {
                out[i / 8] |= (sample >> 4) << (i % 8 * 4);
            } else {
                out[i / 4] |= sample << (i % 4 * 8);
            }
            continue;
        }
        let uv = (tile / 2 * 4 + i / 16) * 8 + (tile % 2 * 4 + i % 8 / 2);
        let cr = chroma[0][uv];
        let cb = chroma[1][uv];
        let r = byte(luma + ((359 * cr + 128) >> 8));
        let g = byte(luma + ((-88 * cb - 183 * cr + 128) >> 8));
        let b = byte(luma + ((454 * cb + 128) >> 8));
        if depth == 2 {
            for (j, c) in [r, g, b].into_iter().enumerate() {
                let n = 3 * i + j;
                out[n / 4] |= u32::from(c) << (n % 4 * 8);
            }
        } else {
            let component = |c: u8| ((u32::from(c) + 4) >> 3).min(31);
            let pixel =
                component(r) | (component(g) << 5) | (component(b) << 10) | ((flags >> 8) & 0x8000);
            out[i / 2] |= pixel << (i % 2 * 16);
        }
    }
    [8, 16, 48, 32][depth as usize]
}
