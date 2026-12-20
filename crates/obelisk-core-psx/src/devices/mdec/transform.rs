//! Fixed-point inverse transform with the matrix programmed by the guest.
pub(crate) const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// The first pass multiplies signed 11-bit coefficients by signed 13-bit
// scales. Its rounded result fits in [-4096,4096]. Even the second pass
// needs at most 8 * 4096 * 4096 + 4095, including the rounding term.
fn scalar_pass(src: &[i32; 64], scale: &[i16; 64], rows: u8) -> [i32; 64] {
    let mut result = [0; 64];
    for y in 0..8 {
        let mut sums = [0xfff; 8];
        let mut mask = rows;
        while mask != 0 {
            let k = mask.trailing_zeros() as usize * 8;
            mask &= mask - 1;
            let value = src[k + y];
            for x in 0..8 {
                sums[x] += value * i32::from(scale[k + x]);
            }
        }
        for x in 0..8 {
            result[y * 8 + x] = sums[x] >> 13;
        }
    }
    result
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon_pass(src: &[i32; 64], scale: &[i16; 64], rows: u8) -> [i32; 64] {
    use core::arch::aarch64::*;
    let mut result = [0; 64];
    for y in 0..8 {
        let mut low = vdupq_n_s32(0xfff);
        let mut high = low;
        let mut mask = rows;
        while mask != 0 {
            let k = mask.trailing_zeros() as usize * 8;
            mask &= mask - 1;
            let value = src[k + y] as i16;
            // k selects one complete scale row.
            let row = unsafe { vld1q_s16(scale.as_ptr().add(k)) };
            low = vmlal_n_s16(low, vget_low_s16(row), value);
            high = vmlal_n_s16(high, vget_high_s16(row), value);
        }
        unsafe {
            let dst = result.as_mut_ptr().add(8 * y);
            vst1q_s32(dst, vshrq_n_s32::<13>(low));
            vst1q_s32(dst.add(4), vshrq_n_s32::<13>(high));
        }
    }
    result
}

pub(crate) fn idct(coeff: &[i32; 64], scale: &[i16; 64], rows: u8) -> [i32; 64] {
    if rows == 0 {
        return [0; 64];
    }
    if rows == 1 && coeff[1..8] == [0; 7] {
        // Guest-programmed scale tables need not have a constant DC row.
        let dc: [i32; 8] = core::array::from_fn(|x| (coeff[0] * i32::from(scale[x]) + 0xfff) >> 13);
        return core::array::from_fn(|i| (dc[i / 8] * i32::from(scale[i % 8]) + 0xfff) >> 13);
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        return unsafe { neon_pass(&neon_pass(coeff, scale, rows), scale, 255) };
    }
    scalar_pass(&scalar_pass(coeff, scale, rows), scale, 255)
}

pub(super) fn pack(
    flags: u32,
    tile: usize,
    y: &[i32; 64],
    chroma: &[[i32; 64]; 2],
    out: &mut [u32; 48],
) -> usize {
    #[cfg(target_arch = "aarch64")]
    if flags & (1 << 26) != 0 && std::arch::is_aarch64_feature_detected!("neon") {
        return unsafe { neon_pack(flags, tile, y, chroma, out) };
    }
    scalar_pack(flags, tile, y, chroma, out)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon_pack(
    flags: u32,
    tile: usize,
    y: &[i32; 64],
    chroma: &[[i32; 64]; 2],
    out: &mut [u32; 48],
) -> usize {
    use core::arch::aarch64::*;
    let rgb15 = flags & (1 << 25) != 0;
    let bias = vdup_n_u8(if flags & (1 << 24) == 0 { 128 } else { 0 });
    if rgb15 {
        out[32..].fill(0);
    }
    for row in 0..8 {
        let uv = (tile / 2 * 4 + row / 2) * 8 + tile % 2 * 4;
        // Each 8-pixel row consumes four chroma pairs, reused horizontally.
        let cr = unsafe { vld1q_s32(chroma[0][uv..uv + 4].as_ptr()) };
        let cb = unsafe { vld1q_s32(chroma[1][uv..uv + 4].as_ptr()) };
        let luma = |column| unsafe {
            let pixels = vld1q_s32(y.as_ptr().add(8 * row + column));
            vmovn_s32(vshrq_n_s32::<23>(vshlq_n_s32::<23>(pixels)))
        };
        let light = vcombine_s16(luma(0), luma(4));
        let channel = |delta| {
            let d = vrshrn_n_s32::<8>(delta);
            let samples = vaddq_s16(light, vcombine_s16(vzip1_s16(d, d), vzip2_s16(d, d)));
            veor_u8(vreinterpret_u8_s8(vqmovn_s16(samples)), bias)
        };
        let r = channel(vmulq_n_s32(cr, 359));
        let g = channel(vmlaq_n_s32(vmulq_n_s32(cb, -88), cr, -183));
        let b = channel(vmulq_n_s32(cb, 454));
        // Each store covers exactly 16 or 24 bytes of the 192-byte output.
        if rgb15 {
            let component = |c| vmovl_u8(vmin_u8(vrshr_n_u8::<3>(c), vdup_n_u8(31)));
            let rg = vorrq_u16(component(r), vshlq_n_u16::<5>(component(g)));
            let blue = vorrq_u16(
                vshlq_n_u16::<10>(component(b)),
                vdupq_n_u16(((flags >> 8) & 0x8000) as u16),
            );
            unsafe {
                vst1q_u16(
                    out.as_mut_ptr().cast::<u16>().add(row * 8),
                    vorrq_u16(rg, blue),
                );
            }
        } else {
            unsafe {
                vst3_u8(
                    out.as_mut_ptr().cast::<u8>().add(row * 24),
                    uint8x8x3_t(r, g, b),
                );
            }
        }
    }
    if rgb15 { 32 } else { 48 }
}

fn scalar_pack(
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

#[cfg(test)]
#[test]
fn sparse_and_extreme_transforms_and_all_pixel_formats_match_dense_scalar() {
    let mut seed = 19u32;
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 16) as i16
    };
    for rows in 0..=255u8 {
        let scale = core::array::from_fn(|_| if rows == 255 { -4096 } else { random() >> 3 });
        let coeff = core::array::from_fn(|i| {
            if rows & (1 << (i / 8)) == 0 || (rows == 1 && i != 0) {
                0
            } else if rows == 255 {
                -1024
            } else {
                i32::from(random() >> 5)
            }
        });
        let expected = scalar_pass(&scalar_pass(&coeff, &scale, 255), &scale, 255);
        assert_eq!(idct(&coeff, &scale, rows), expected);
        let chroma = core::array::from_fn(|_| core::array::from_fn(|_| i32::from(random() >> 1)));
        for format in 0..16 {
            let mut actual = [1; 48];
            let mut reference = [2; 48];
            let tile = usize::from(rows % 4);
            assert_eq!(
                pack(format << 23, tile, &expected, &chroma, &mut actual),
                scalar_pack(format << 23, tile, &expected, &chroma, &mut reference)
            );
            assert_eq!(actual, reference);
        }
    }
}
