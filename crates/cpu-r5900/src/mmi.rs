use crate::{Cpu, sx};

fn divide(x: u32, y: u32, signed: bool) -> (u32, u32) {
    if y == 0 {
        return (
            if signed && (x as i32) < 0 {
                1
            } else {
                u32::MAX
            },
            x,
        );
    }
    if signed {
        let (a, b) = (x as i32, y as i32);
        (a.wrapping_div(b) as u32, a.wrapping_rem(b) as u32)
    } else {
        (x / y, x % y)
    }
}

impl Cpu {
    #[inline(always)]
    pub(crate) fn multiply(&mut self, op: u32, x: u32, y: u32, rd: usize, second: bool) {
        let (hi, lo) = if second {
            (&mut self.hi1, &mut self.lo1)
        } else {
            (&mut self.hi, &mut self.lo)
        };
        if op >= 26 {
            let (q, r) = divide(x, y, op == 26);
            *lo = sx(q);
            *hi = sx(r);
        } else {
            let mut product = if op & 1 == 0 {
                sx(x).wrapping_mul(sx(y))
            } else {
                x as u64 * y as u64
            };
            if op < 2 {
                product = product.wrapping_add((*hi << 32) | (*lo as u32 as u64))
            }
            *lo = sx(product as u32);
            *hi = sx((product >> 32) as u32);
            self.write(rd, sx(product as u32))
        }
    }
    pub(crate) fn mmi(&mut self, w: u32) -> Result<(), u8> {
        self.mmi_op(w, w & 63, w >> 6 & 31)
    }
    /// With a constant function `f` and shift or second function `k`, only
    /// that operation remains.
    #[inline(always)]
    pub(crate) fn mmi_op(&mut self, w: u32, f: u32, k: u32) -> Result<(), u8> {
        let a = self.gpr[(w >> 21 & 31) as usize];
        let b = self.gpr[(w >> 16 & 31) as usize];
        let d = (w >> 11 & 31) as usize;
        let pair = |l: u64, h: u64| l as u128 | ((h as u128) << 64);
        match f {
            0 | 1 | 24..=27 | 32 | 33 => self.multiply(f & 31, a as u32, b as u32, d, f >= 24),
            16 => self.write(d, self.hi1),
            17 => self.hi1 = a as u64,
            18 => self.write(d, self.lo1),
            19 => self.lo1 = a as u64,
            4 => {
                let count = |x: u32| (if x >> 31 == 0 { x } else { !x }).leading_zeros() - 1;
                self.write(
                    d,
                    count(a as u32) as u64 | ((count((a >> 32) as u32) as u64) << 32),
                )
            }
            8 | 40 => self.gpr[d] = packed(a, b, k, f == 40, self.sa)?,
            9 | 41 => {
                self.gpr[d] = match (f, k) {
                    (9, 8) => pair(self.hi, self.hi1),
                    (9, 9) => pair(self.lo, self.lo1),
                    (41, 8) => {
                        self.hi = a as u64;
                        self.hi1 = (a >> 64) as u64;
                        return Ok(());
                    }
                    (41, 9) => {
                        self.lo = a as u64;
                        self.lo1 = (a >> 64) as u64;
                        return Ok(());
                    }
                    (9, 10) | (41, 10) => {
                        let mut result = 0;
                        for i in 0..4 {
                            let (l, h) = if f == 9 {
                                (16 * i, 64 + 16 * i)
                            } else {
                                (32 * i, 32 * i)
                            };
                            let word = ((b >> l) & 0xffff) | (((a >> h) & 0xffff) << 16);
                            result |= word << (i * 32);
                        }
                        result
                    }
                    (9, 14) => pair(b as u64, a as u64),
                    (9, 16 | 17 | 20 | 21 | 28) => self.half_products(a, b, k),
                    (9, 29) => {
                        let y = b as i16 as i32 as u32;
                        let mut quotients = 0u128;
                        let mut remainders = 0u128;
                        for n in [0, 32, 64, 96] {
                            let (q, r) = divide((a >> n) as u32, y, true);
                            quotients |= (q as u128) << n;
                            remainders |= (r as u128) << n;
                        }
                        self.lo = quotients as u64;
                        self.lo1 = (quotients >> 64) as u64;
                        self.hi = remainders as u64;
                        self.hi1 = (remainders >> 64) as u64;
                        return Ok(());
                    }
                    (41, 14) => pair((a >> 64) as u64, (b >> 64) as u64),
                    (9, 18) => a & b,
                    (9, 19) => a ^ b,
                    (41, 18) => a | b,
                    (41, 19) => !(a | b),
                    (9, 26) => permute(b, 16, &[2, 1, 0, 3, 6, 5, 4, 7]),
                    (9, 27) => permute(b, 16, &[3, 2, 1, 0, 7, 6, 5, 4]),
                    (9, 30) => permute(b, 32, &[2, 1, 0, 3]),
                    (9, 31) => permute(b, 32, &[1, 2, 0, 3]),
                    (41, 26) => permute(b, 16, &[0, 2, 1, 3, 4, 6, 5, 7]),
                    (41, 27) => permute(b, 16, &[0, 0, 0, 0, 4, 4, 4, 4]),
                    (41, 30) => permute(b, 32, &[0, 2, 1, 3]),
                    (9, 2 | 3) | (41, 3) => {
                        let shift = |x: u32, n: u32| {
                            sx(if f == 41 {
                                (x as i32).wrapping_shr(n) as u32
                            } else if k == 2 {
                                x.wrapping_shl(n)
                            } else {
                                x.wrapping_shr(n)
                            })
                        };
                        pair(
                            shift(b as u32, a as u32),
                            shift((b >> 64) as u32, (a >> 64) as u32),
                        )
                    }
                    (_, 0 | 12 | 13) | (9, 4) => {
                        let mut out = 0;
                        for shift in [0u32, 64] {
                            let (x, y) = ((a >> shift) as u32, (b >> shift) as u32);
                            let (hi, lo) = if shift == 0 {
                                (&mut self.hi, &mut self.lo)
                            } else {
                                (&mut self.hi1, &mut self.lo1)
                            };
                            if k == 13 {
                                let (q, r) = divide(x, y, f == 9);
                                *lo = sx(q);
                                *hi = sx(r);
                                continue;
                            }
                            let p = if f == 9 {
                                sx(x).wrapping_mul(sx(y))
                            } else {
                                x as u64 * y as u64
                            };
                            let old = (*hi << 32) | (*lo as u32 as u64);
                            let v = match k {
                                0 => old.wrapping_add(p),
                                4 => old.wrapping_sub(p),
                                _ => p,
                            };
                            *lo = sx(v as u32);
                            *hi = sx((v >> 32) as u32);
                            out |= (v as u128) << shift;
                        }
                        if k == 13 {
                            return Ok(());
                        }
                        out
                    }
                    _ => return Err(10),
                }
            }
            48 if k < 2 => {
                let combine =
                    |lo: u64, hi: u64| ((lo >> (32 * k)) & 0xffffffff) | ((hi >> (32 * k)) << 32);
                self.gpr[d] = pair(combine(self.lo, self.hi), combine(self.lo1, self.hi1))
            }
            48 if k == 2 => {
                let sat = |lo: u64, hi: u64| {
                    let signed = ((hi << 32) | u64::from(lo as u32)) as i64;
                    signed.clamp(i32::MIN as i64, i32::MAX as i64) as u64
                };
                self.gpr[d] = pair(sat(self.lo, self.hi), sat(self.lo1, self.hi1));
            }
            48 if k == 3 || k == 4 => {
                let narrow = |x: u32| {
                    if k == 3 {
                        x as u16
                    } else {
                        (x as i32).clamp(i16::MIN as i32, i16::MAX as i32) as u16
                    }
                };
                let mut result = 0;
                for (i, v) in [self.lo, self.hi, self.lo1, self.hi1]
                    .into_iter()
                    .enumerate()
                {
                    let word =
                        u32::from(narrow(v as u32)) | (u32::from(narrow((v >> 32) as u32)) << 16);
                    result |= u128::from(word) << (32 * i);
                }
                self.gpr[d] = result;
            }
            49 if k == 0 => {
                for (i, v) in [&mut self.lo, &mut self.hi, &mut self.lo1, &mut self.hi1]
                    .into_iter()
                    .enumerate()
                {
                    *v = (*v & !0xffff_ffff) | u64::from((a >> (i * 32)) as u32);
                }
            }
            52 | 54 | 55 | 60 | 62 | 63 => {
                let bits = if f < 60 { 16 } else { 32 };
                let k = k & (bits as u32 - 1);
                let mut out = 0;
                for n in (0..128).step_by(bits) {
                    let v = (b >> n) as i64;
                    let v = (v << (64 - bits)) >> (64 - bits);
                    let mask = (1i64 << bits) - 1;
                    let value = match f & 3 {
                        0 => v << k,
                        2 => (v & mask) >> k,
                        _ => v >> k,
                    };
                    out |= ((value & mask) as u128) << n
                }
                self.gpr[d] = out
            }
            _ => return Err(10),
        }
        Ok(())
    }

    // Each pair of halfwords shares a 64-bit accumulator. Only the even
    // word of each accumulator also goes to the destination GPR.
    #[inline(always)]
    fn half_products(&mut self, a: u128, b: u128, k: u32) -> u128 {
        let product = |n: usize| {
            let x = (a >> n) as i16;
            let y = (b >> n) as i16;
            (i32::from(x) * i32::from(y)) as u32
        };
        let mut out = 0u128;
        for (i, acc) in [&mut self.lo, &mut self.hi, &mut self.lo1, &mut self.hi1]
            .into_iter()
            .enumerate()
        {
            let x = product(32 * i);
            let y = product(32 * i + 16);
            let combine = |old: u32, p: u32| match k {
                16 => old.wrapping_add(p),
                20 => old.wrapping_sub(p),
                _ => p,
            };
            let lo = match k {
                17 => y.wrapping_add(x),
                21 => y.wrapping_sub(x),
                _ => combine(*acc as u32, x),
            };
            // Horizontal operations also write the odd product into the
            // upper half of each accumulator. PHMSBH leaves it inverted.
            let hi = match k {
                17 => y,
                21 => !y,
                _ => combine((*acc >> 32) as u32, y),
            };
            *acc = u64::from(lo) | (u64::from(hi) << 32);
            out |= u128::from(lo) << (32 * i);
        }
        out
    }
}
fn permute(v: u128, bits: usize, lanes: &[usize]) -> u128 {
    lanes.iter().enumerate().fold(0, |out, (i, j)| {
        out | ((v >> (j * bits)) & ((1 << bits) - 1)) << (i * bits)
    })
}
#[inline(always)]
fn packed(a: u128, b: u128, k: u32, one: bool, sa: u32) -> Result<u128, u8> {
    if !one && (k == 30 || k == 31) {
        let mut out = 0u128;
        for i in [0, 32, 64, 96] {
            let x = (b >> i) as u32;
            let v = if k == 30 {
                ((x & 0x1f) << 3) | ((x & 0x3e0) << 6) | ((x & 0x7c00) << 9) | ((x & 0x8000) << 16)
            } else {
                ((x >> 3) & 0x1f) | ((x >> 6) & 0x3e0) | ((x >> 9) & 0x7c00) | ((x >> 16) & 0x8000)
            };
            out |= u128::from(v) << i;
        }
        return Ok(out);
    }
    if one && k == 27 {
        let n = sa & 127;
        return Ok(if n == 0 {
            b
        } else {
            (b >> n) | (a << (128 - n))
        });
    }

    if let Some(v) = vector(a, b, k, one) {
        return Ok(v);
    }
    lanes(a, b, k, one)
}

// Portable implementation also serves as an independent SIMD test oracle.
fn lanes(a: u128, b: u128, k: u32, one: bool) -> Result<u128, u8> {
    let bits = match (k >> 2) & 3 {
        0 => 32,
        1 => 16,
        2 => 8,
        _ => return Err(10),
    };
    let mask = (1i64 << bits) - 1;
    let sign = 1i64 << (bits - 1);
    let mut out = 0;
    let lane = |value: u128, n: u32| ((value >> (n * bits)) as i64) & mask;
    for n in 0..128 / bits {
        let (x, y) = (lane(a, n), lane(b, n));
        let (i, j) = ((x ^ sign) - sign, (y ^ sign) - sign);
        let result = match (one, k >= 16, k & 3) {
            (false, false, 0) => i + j,
            (false, false, 1) => i - j,
            (false, false, 2) => -i64::from(i > j),
            (false, false, 3) if bits != 8 => i.max(j),
            (true, false, 0) if k == 4 => {
                if n < 4 {
                    i - j
                } else {
                    i + j
                }
            }
            (true, false, 1) if bits != 8 => j.abs().min(sign - 1),
            (true, false, 2) => -i64::from(i == j),
            (true, false, 3) if bits != 8 => i.min(j),
            (false, true, 0) => (i + j).clamp(-sign, sign - 1),
            (false, true, 1) => (i - j).clamp(-sign, sign - 1),
            (true, true, 0) => (x + y).min(mask),
            (true, true, 1) => (x - y).max(0),
            (_, true, 2) => lane(
                if n % 2 == 0 { b } else { a },
                n / 2 + if one { 64 / bits } else { 0 },
            ),
            (false, true, 3) => lane(if n < 64 / bits { b } else { a }, n * 2 % (128 / bits)),
            _ => return Err(10),
        };
        out |= ((result & mask) as u128) << (n * bits)
    }
    Ok(out)
}

#[cfg(all(
    target_arch = "aarch64",
    target_feature = "neon",
    target_endian = "little"
))]
#[inline(always)]
fn vector(a: u128, b: u128, k: u32, one: bool) -> Option<u128> {
    use core::{arch::aarch64::*, mem::transmute};
    macro_rules! op {
        ($func:ident,$ty:ty) => {
            op!($func, $ty, $ty)
        };
        ($func:ident,$ty:ty,$out:ty) => {
            transmute::<$out, u128>($func(transmute::<u128, $ty>(a), transmute::<u128, $ty>(b)))
        };
    }
    // NEON is enabled at compile time. The integer vectors and u128
    // are all 16-byte values with no invalid bit patterns or padding.
    unsafe {
        Some(match (one, k) {
            (false, 0) => op!(vaddq_s32, int32x4_t),
            (false, 1) => op!(vsubq_s32, int32x4_t),
            (false, 2) => op!(vcgtq_s32, int32x4_t, uint32x4_t),
            (false, 3) => op!(vmaxq_s32, int32x4_t),
            (false, 4) => op!(vaddq_s16, int16x8_t),
            (false, 5) => op!(vsubq_s16, int16x8_t),
            (false, 6) => op!(vcgtq_s16, int16x8_t, uint16x8_t),
            (false, 7) => op!(vmaxq_s16, int16x8_t),
            (false, 8) => op!(vaddq_s8, int8x16_t),
            (false, 9) => op!(vsubq_s8, int8x16_t),
            (false, 10) => op!(vcgtq_s8, int8x16_t, uint8x16_t),
            (false, 16) => op!(vqaddq_s32, int32x4_t),
            (false, 17) => op!(vqsubq_s32, int32x4_t),
            (false, 20) => op!(vqaddq_s16, int16x8_t),
            (false, 21) => op!(vqsubq_s16, int16x8_t),
            (false, 24) => op!(vqaddq_s8, int8x16_t),
            (false, 25) => op!(vqsubq_s8, int8x16_t),
            (true, 2) => op!(vceqq_s32, int32x4_t, uint32x4_t),
            (true, 3) => op!(vminq_s32, int32x4_t),
            (true, 6) => op!(vceqq_s16, int16x8_t, uint16x8_t),
            (true, 7) => op!(vminq_s16, int16x8_t),
            (true, 10) => op!(vceqq_s8, int8x16_t, uint8x16_t),
            (true, 16) => op!(vqaddq_u32, uint32x4_t),
            (true, 17) => op!(vqsubq_u32, uint32x4_t),
            (true, 20) => op!(vqaddq_u16, uint16x8_t),
            (true, 21) => op!(vqsubq_u16, uint16x8_t),
            (true, 24) => op!(vqaddq_u8, uint8x16_t),
            (true, 25) => op!(vqsubq_u8, uint8x16_t),
            _ => return None,
        })
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
fn vector(a: u128, b: u128, k: u32, one: bool) -> Option<u128> {
    use core::{arch::x86_64::*, mem::transmute};
    // SSE2 is enabled at compile time. __m128i and u128 accept every
    // possible pattern of the same 128 bits.
    unsafe {
        let (x, y) = (transmute::<u128, __m128i>(a), transmute::<u128, __m128i>(b));
        let result = match (one, k) {
            (false, 0) => _mm_add_epi32(x, y),
            (false, 1) => _mm_sub_epi32(x, y),
            (false, 2) => _mm_cmpgt_epi32(x, y),
            (false, 4) => _mm_add_epi16(x, y),
            (false, 5) => _mm_sub_epi16(x, y),
            (false, 6) => _mm_cmpgt_epi16(x, y),
            (false, 7) => _mm_max_epi16(x, y),
            (false, 8) => _mm_add_epi8(x, y),
            (false, 9) => _mm_sub_epi8(x, y),
            (false, 10) => _mm_cmpgt_epi8(x, y),
            (false, 20) => _mm_adds_epi16(x, y),
            (false, 21) => _mm_subs_epi16(x, y),
            (false, 24) => _mm_adds_epi8(x, y),
            (false, 25) => _mm_subs_epi8(x, y),
            (true, 2) => _mm_cmpeq_epi32(x, y),
            (true, 6) => _mm_cmpeq_epi16(x, y),
            (true, 7) => _mm_min_epi16(x, y),
            (true, 10) => _mm_cmpeq_epi8(x, y),
            (true, 20) => _mm_adds_epu16(x, y),
            (true, 21) => _mm_subs_epu16(x, y),
            (true, 24) => _mm_adds_epu8(x, y),
            (true, 25) => _mm_subs_epu8(x, y),
            _ => return None,
        };
        Some(transmute::<__m128i, u128>(result))
    }
}

#[cfg(not(any(
    all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little"
    ),
    all(target_arch = "x86_64", target_feature = "sse2")
)))]
fn vector(_: u128, _: u128, _: u32, _: bool) -> Option<u128> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_vector_matches_widened_integer_lanes() {
        let mut seed = 7u128;
        let mut next = || {
            seed = seed
                .wrapping_mul(0x2360ed051fc65da44385df649fccf645)
                .wrapping_add(1);
            seed
        };
        for _ in 0..512 {
            let (a, b) = (next(), next());
            for one in [false, true] {
                for k in 0..32 {
                    if let Some(v) = vector(a, b, k, one) {
                        assert_eq!(Ok(v), lanes(a, b, k, one), "MMI{} sub-op {k}", one as u8);
                    }
                }
            }
        }
    }

    #[test]
    fn pack_colors_and_mixed_halfword_add_subtract() {
        let colors = 0x0000ffff_000003e0_00007c00_0000801fu128;
        let expanded = packed(0, colors, 30, false, 0).unwrap();
        assert_eq!(expanded, 0x80f8f8f8_0000f800_00f80000_800000f8);
        assert_eq!(packed(0, expanded, 31, false, 0), Ok(colors));
        assert_eq!(
            packed(0, 0x0001000100010001_0001000100010001, 4, true, 0),
            Ok(0x0001000100010001_ffffffffffffffff)
        );
        assert_eq!(packed(0, 0, 0, true, 0), Err(10));
    }

    #[test]
    fn halfword_products_accumulators_and_broadcast_division() {
        let mut cpu = Cpu::new(0);
        cpu.gpr[1] = 0x0008_0007_0006_0005_0004_0003_0002_ffff;
        cpu.gpr[2] = 0x0002_0002_0002_0002_0002_0002_0002_0002;
        let op = |cpu: &mut Cpu, f: u32, k: u32| {
            cpu.mmi(f | k << 6 | 1 << 21 | 2 << 16 | 3 << 11).unwrap();
            cpu.gpr[3]
        };
        assert_eq!(op(&mut cpu, 9, 28), 0x0000000e_0000000a_00000006_fffffffe);
        assert_eq!(op(&mut cpu, 48, 1), 0x00000010_0000000c_00000008_00000004);
        assert_eq!(op(&mut cpu, 9, 16), 0x0000001c_00000014_0000000c_fffffffc);
        assert_eq!(op(&mut cpu, 9, 20), 0x0000000e_0000000a_00000006_fffffffe);
        assert_eq!(
            op(&mut cpu, 48, 3),
            0x0010_000e_000c_000a_0008_0006_0004_fffe
        );
        assert_eq!(op(&mut cpu, 9, 17), 0x0000001e_00000016_0000000e_00000002);
        assert_eq!(op(&mut cpu, 9, 21), 0x00000002_00000002_00000002_00000006);
        cpu.gpr[1] = 0x00000009_00000004_fffffffb_00000002;
        op(&mut cpu, 49, 0);
        assert_eq!(op(&mut cpu, 48, 0), cpu.gpr[1]);
        op(&mut cpu, 9, 29);
        assert_eq!(op(&mut cpu, 9, 9), 0x00000004_00000002_fffffffe_00000001);
        assert_eq!(op(&mut cpu, 9, 8), 0x00000001_00000000_ffffffff_00000000);
    }
}
