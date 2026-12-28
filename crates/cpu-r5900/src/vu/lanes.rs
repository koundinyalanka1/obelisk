//! Four-lane kernels over raw guest words. Arithmetic is carried out in
//! doubles and truncated, exactly like the scalar unpack and pack.
use crate::float::{pack, unpack};

pub const ADD: u8 = 0;
pub const SUB: u8 = 1;
pub const MUL: u8 = 2;
pub const MADD: u8 = 3;
pub const MSUB: u8 = 4;

/// Bit 3 of an instruction's lane mask selects X, bit 0 selects W.
pub const MASKS: [[u32; 4]; 16] = {
    let mut table = [[0; 4]; 16];
    let mut n = 0;
    while n < 64 {
        if (n / 4) & (8 >> (n % 4)) != 0 {
            table[n / 4][n % 4] = u32::MAX;
        }
        n += 1;
    }
    table
};

/// The MAC bits of each lane that a mask selects, one per condition.
pub const WEIGHTS: [[u32; 4]; 16] = {
    let mut table = MASKS;
    let mut n = 0;
    while n < 64 {
        table[n / 4][n % 4] &= 0x8888 >> (n % 4);
        n += 1;
    }
    table
};

// VU addition aligns the operands before summing. Once all 24
// significand bits have shifted beyond the guard position, even
// subtraction cannot borrow from the retained significand. Widening
// first would preserve that tiny term and truncate one bit too low.
#[inline]
pub(super) fn add(a: f64, b: f64) -> f64 {
    let ex = (a.to_bits() >> 52) & 2047;
    let ey = (b.to_bits() >> 52) & 2047;
    if ex + 24 < ey {
        b
    } else if ey + 24 < ex {
        a
    } else {
        a + b
    }
}

#[inline(always)]
fn calculate<const F: u8>(x: [u32; 4], y: [u32; 4], acc: [u32; 4], broadcast: bool) -> [f64; 4] {
    // Keep the four calls visible to the optimizer. An out-of-line
    // array initializer hides the shared multiplier from the caller.
    let lane = |l: usize| {
        let (x, y, a) = (
            unpack(x[l]),
            unpack(y[if broadcast { 0 } else { l }]),
            unpack(acc[l]),
        );
        match F {
            ADD => add(x, y),
            SUB => add(x, -y),
            MUL => x * y,
            MADD => a + x * y,
            _ => a - x * y,
        }
    };
    [lane(0), lane(1), lane(2), lane(3)]
}

/// Results before the write mask and their MAC flags. Exponent 255 and
/// overflow have no counterpart in the host format.
#[cold]
#[inline(never)]
pub fn exact<const F: u8>(x: [u32; 4], y: [u32; 4], acc: [u32; 4], mask: u8) -> ([u32; 4], u16) {
    let values = calculate::<F>(x, y, acc, false);
    let (bits, mac) = pack_scalar(values);
    (bits, mac & (u16::from(mask) * 0x1111))
}

pub fn pack_scalar(values: [f64; 4]) -> ([u32; 4], u16) {
    let packed = values.map(pack);
    let flags: [u16; 4] = core::array::from_fn(|l| {
        let v = values[l];
        let bits = packed[l];
        let zero = bits << 1 == 0;
        u16::from(zero)
            | ((bits >> 31) as u16) << 4
            | u16::from(v != 0. && zero) << 8
            | u16::from(v.abs() > unpack(0x7fffffff)) << 12
    });
    (
        packed,
        flags[0] << 3 | flags[1] << 2 | flags[2] << 1 | flags[3],
    )
}

pub use host::*;

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod host {
    // SAFETY, throughout: the configuration enables NEON, and every pointer
    // comes from an array that spans the register.
    use super::*;
    use core::arch::aarch64::*;

    pub type Quad = uint32x4_t;

    #[inline(always)]
    pub fn load(v: &[u32; 4]) -> Quad {
        unsafe { vld1q_u32(v.as_ptr()) }
    }
    #[inline(always)]
    pub fn store(v: Quad, to: &mut [u32; 4]) {
        unsafe { vst1q_u32(to.as_mut_ptr(), v) }
    }
    #[inline(always)]
    pub fn load_bytes(v: &[u8; 16]) -> Quad {
        unsafe { vreinterpretq_u32_u8(vld1q_u8(v.as_ptr())) }
    }
    #[inline(always)]
    pub fn store_bytes(v: Quad, to: &mut [u8; 16]) {
        unsafe { vst1q_u8(to.as_mut_ptr(), vreinterpretq_u8_u32(v)) }
    }
    #[inline(always)]
    pub fn splat(v: u32) -> Quad {
        unsafe { vdupq_n_u32(v) }
    }
    #[inline(always)]
    pub fn select(mask: Quad, yes: Quad, no: Quad) -> Quad {
        unsafe { vbslq_u32(mask, yes, no) }
    }
    /// YZWX.
    #[inline(always)]
    pub fn rotate(v: Quad) -> Quad {
        unsafe { vextq_u32::<1>(v, v) }
    }
    #[inline(always)]
    fn permute(v: Quad, order: [u8; 4]) -> Quad {
        unsafe {
            let bytes: [u8; 16] = core::array::from_fn(|n| 4 * order[n / 4] + n as u8 % 4);
            let table = vld1q_u8(bytes.as_ptr());
            vreinterpretq_u32_u8(vqtbl1q_u8(vreinterpretq_u8_u32(v), table))
        }
    }
    #[inline(always)]
    pub fn yzxy(v: Quad) -> Quad {
        permute(v, [1, 2, 0, 1])
    }
    #[inline(always)]
    pub fn zxyz(v: Quad) -> Quad {
        permute(v, [2, 0, 1, 2])
    }
    #[inline(always)]
    pub fn magnitude(v: Quad) -> Quad {
        unsafe { vandq_u32(v, vdupq_n_u32(0x7fffffff)) }
    }

    // Exponent zero is a signed zero. Exponent 255 becomes an infinity or a
    // NaN, which no operation below turns back into a finite result.
    #[inline(always)]
    fn flush(v: Quad) -> float32x4_t {
        unsafe {
            let normal = vtstq_u32(v, vdupq_n_u32(0x7f800000));
            vreinterpretq_f32_u32(vandq_u32(v, vorrq_u32(normal, vdupq_n_u32(1 << 31))))
        }
    }
    #[inline(always)]
    fn widen(v: Quad) -> [float64x2_t; 2] {
        unsafe {
            let v = flush(v);
            [vcvt_f64_f32(vget_low_f32(v)), vcvt_high_f64_f32(v)]
        }
    }

    /// All bits of the lanes with a nonzero word.
    #[inline(always)]
    pub fn nonzero(v: Quad) -> Quad {
        unsafe { vtstq_u32(v, v) }
    }

    #[inline(always)]
    fn pack(v: [float64x2_t; 2], weights: Quad) -> (Quad, u32) {
        unsafe {
            let [a, b] = v.map(|v| vreinterpretq_u64_f64(v));
            let top = vuzp2q_u32(vreinterpretq_u32_u64(a), vreinterpretq_u32_u64(b));
            // Shift out the sign and compare against the correspondingly
            // shifted bounds. The lanes with magnitude zero are a subset
            // of the flushed lanes. Subtracting their all-ones mask leaves
            // just the nonzero lanes that underflowed.
            let mag = vshlq_n_u32::<1>(top);
            let sign = vandq_u32(top, vdupq_n_u32(1 << 31));
            let zero = vcltq_u32(mag, vdupq_n_u32(897 << 21));
            let under = vsubq_u32(zero, vceqzq_u32(mag));
            let wide = vcgeq_u32(mag, vdupq_n_u32(0x47ffffff << 1));
            let negative = vreinterpretq_u32_s32(vshrq_n_s32::<31>(vreinterpretq_s32_u32(top)));
            let raw = vsubq_u32(
                vshrn_high_n_u64::<29>(vshrn_n_u64::<29>(a), b),
                vdupq_n_u32(896 << 23),
            );
            let bits = vorrq_u32(sign, vbicq_u32(raw, zero));
            // One nibble per condition, from the lowest.
            let nibbles = vsliq_n_u32::<8>(vsliq_n_u32::<4>(zero, negative), under);
            let nibbles = vsliq_n_u32::<12>(nibbles, wide);
            let mac = vaddvq_u32(vandq_u32(nibbles, weights));
            (bits, mac)
        }
    }

    /// A broadcast starts with four copies of one word in y.
    /// Fails if an enabled lane needs the exact path.
    #[inline(always)]
    pub fn arithmetic<const F: u8>(
        x: Quad,
        y: Quad,
        acc: Quad,
        weights: Quad,
        broadcast: bool,
    ) -> Option<(Quad, u16)> {
        unsafe {
            // As in add(), discard only the smaller operand when the
            // gap exceeds 24 bits. The larger operand is then nonzero.
            let (x, y) = if matches!(F, ADD | SUB) {
                let exponent = vdupq_n_u32(0x7f800000);
                let gap = vdupq_n_u32(24 << 23);
                let ex = vandq_u32(x, exponent);
                let ey = vandq_u32(y, exponent);
                (
                    vbicq_u32(x, vcgtq_u32(ey, vaddq_u32(ex, gap))),
                    vbicq_u32(y, vcgtq_u32(ex, vaddq_u32(ey, gap))),
                )
            } else {
                (x, y)
            };
            let x = widen(x);
            // A scalar multiplier has identical halves. ADD and SUB may
            // have discarded it in only some lanes during alignment.
            let y = if broadcast && matches!(F, MUL | MADD | MSUB) {
                // Flush the scalar before duplicating it. This lets the
                // host use one word load and preserves the sign of zero.
                let v = vgetq_lane_u32::<0>(y);
                let bits = if v & 0x7f800000 == 0 {
                    v & (1 << 31)
                } else {
                    v
                };
                [vcvt_f64_f32(vreinterpret_f32_u32(vdup_n_u32(bits))); 2]
            } else {
                widen(y)
            };
            // The product of two words is exact, so fusing rounds alike.
            let [lo, hi] = [0, 1].map(|n| match F {
                ADD => vaddq_f64(x[n], y[n]),
                SUB => vsubq_f64(x[n], y[n]),
                MUL => vmulq_f64(x[n], y[n]),
                MADD => vfmaq_f64(widen(acc)[n], x[n], y[n]),
                _ => vfmsq_f64(widen(acc)[n], x[n], y[n]),
            });
            let (bits, mac) = pack([lo, hi], weights);
            (mac & 0xf000 == 0).then_some((bits, mac as u16))
        }
    }

    // Order words as numbers: sign and magnitude, with a single zero.
    #[inline(always)]
    fn key(v: Quad) -> int32x4_t {
        unsafe {
            let v = vreinterpretq_u32_f32(flush(v));
            let sign = vshrq_n_s32::<31>(vreinterpretq_s32_u32(v));
            let mag = vreinterpretq_s32_u32(vandq_u32(v, vdupq_n_u32(0x7fffffff)));
            vsubq_s32(veorq_s32(mag, sign), sign)
        }
    }
    /// Keep the original bits. A tie selects the right operand.
    #[inline(always)]
    pub fn extreme<const MIN: bool>(x: Quad, y: Quad) -> Quad {
        unsafe {
            let (a, b) = (key(x), key(y));
            let left = if MIN {
                vcltq_s32(a, b)
            } else {
                vcgtq_s32(a, b)
            };
            vbslq_u32(left, x, y)
        }
    }

    #[inline(always)]
    pub fn from_integer<const N: i32>(v: Quad) -> Quad {
        unsafe {
            let v = vreinterpretq_s32_u32(v);
            let half = |v: int64x2_t| match N {
                0 => vcvtq_f64_s64(v),
                4 => vcvtq_n_f64_s64::<4>(v),
                12 => vcvtq_n_f64_s64::<12>(v),
                _ => vcvtq_n_f64_s64::<15>(v),
            };
            let [a, b] = [half(vmovl_s32(vget_low_s32(v))), half(vmovl_high_s32(v))]
                .map(|v| vreinterpretq_u64_f64(v));
            let zero = vceqq_s32(v, vdupq_n_s32(0));
            let raw = vsubq_u32(
                vshrn_high_n_u64::<29>(vshrn_n_u64::<29>(a), b),
                vdupq_n_u32(896 << 23),
            );
            let sign = vandq_u32(vreinterpretq_u32_s32(v), vdupq_n_u32(1 << 31));
            vorrq_u32(sign, vbicq_u32(raw, zero))
        }
    }
    /// Saturates, including from exponent 255.
    #[inline(always)]
    pub fn to_integer<const N: i32>(v: Quad) -> Quad {
        unsafe {
            let mag = vminq_u32(
                vandq_u32(v, vdupq_n_u32(0x7fffffff)),
                vdupq_n_u32(0x7f7fffff),
            );
            let v = vreinterpretq_f32_u32(vorrq_u32(mag, vandq_u32(v, vdupq_n_u32(1 << 31))));
            vreinterpretq_u32_s32(match N {
                0 => vcvtq_s32_f32(v),
                4 => vcvtq_n_s32_f32::<4>(v),
                12 => vcvtq_n_s32_f32::<12>(v),
                _ => vcvtq_n_s32_f32::<15>(v),
            })
        }
    }

    /// Two bits per lane from X: above |W|, below -|W|.
    #[inline(always)]
    pub fn clip(x: Quad, w: u32) -> u32 {
        unsafe {
            let mag = |v| vandq_u32(vreinterpretq_u32_f32(flush(v)), vdupq_n_u32(0x7fffffff));
            let outside = vcgtq_u32(mag(x), mag(vdupq_n_u32(w)));
            let negative = vreinterpretq_u32_s32(vshrq_n_s32::<31>(vreinterpretq_s32_u32(x)));
            let above = vld1q_u32([1, 4, 16, 0].as_ptr());
            let below = vld1q_u32([2, 8, 32, 0].as_ptr());
            vaddvq_u32(vandq_u32(outside, vbslq_u32(negative, below, above)))
        }
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
use portable as host;

// Tests compare these lanes with NEON where both exist.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
mod portable {
    use super::*;

    pub type Quad = [u32; 4];

    #[inline(always)]
    pub fn load(v: &[u32; 4]) -> Quad {
        *v
    }
    #[inline(always)]
    pub fn store(v: Quad, to: &mut [u32; 4]) {
        *to = v;
    }
    #[inline(always)]
    pub fn load_bytes(v: &[u8; 16]) -> Quad {
        let words = v.as_chunks::<4>().0;
        core::array::from_fn(|l| u32::from_le_bytes(words[l]))
    }
    #[inline(always)]
    pub fn store_bytes(v: Quad, to: &mut [u8; 16]) {
        for (dst, word) in to.as_chunks_mut::<4>().0.iter_mut().zip(v) {
            *dst = word.to_le_bytes();
        }
    }
    #[inline(always)]
    pub fn splat(v: u32) -> Quad {
        [v; 4]
    }
    #[inline(always)]
    pub fn select(mask: Quad, yes: Quad, no: Quad) -> Quad {
        core::array::from_fn(|l| yes[l] & mask[l] | no[l] & !mask[l])
    }
    #[inline(always)]
    pub fn rotate(v: Quad) -> Quad {
        [v[1], v[2], v[3], v[0]]
    }
    #[inline(always)]
    pub fn yzxy(v: Quad) -> Quad {
        [v[1], v[2], v[0], v[1]]
    }
    #[inline(always)]
    pub fn zxyz(v: Quad) -> Quad {
        [v[2], v[0], v[1], v[2]]
    }
    #[inline(always)]
    pub fn magnitude(v: Quad) -> Quad {
        v.map(|v| v & 0x7fffffff)
    }
    #[inline(always)]
    pub fn nonzero(v: Quad) -> Quad {
        v.map(|v| if v == 0 { 0 } else { u32::MAX })
    }
    #[inline(always)]
    pub fn arithmetic<const F: u8>(
        x: Quad,
        y: Quad,
        acc: Quad,
        weights: Quad,
        broadcast: bool,
    ) -> Option<(Quad, u16)> {
        let values = if matches!(F, ADD | SUB) {
            // Apply the same exponent cutoff as add before unpacking.
            // A discarded operand is paired with a nonzero value.
            let lane = |i: usize| {
                let (a, b) = (x[i], y[i]);
                let (ea, eb) = (a & 0x7f800000, b & 0x7f800000);
                let a = if ea + (24 << 23) < eb { 0 } else { a };
                let b = if eb + (24 << 23) < ea { 0 } else { b };
                if F == SUB {
                    unpack(a) - unpack(b)
                } else {
                    unpack(a) + unpack(b)
                }
            };
            [lane(0), lane(1), lane(2), lane(3)]
        } else {
            calculate::<F>(x, y, acc, broadcast)
        };
        // Build one set of condition bits per lane before applying the
        // caller's weights. Keep these word operations independent so
        // the compiler can evaluate four at once.
        let mut flags = [0; 4];
        let lanes = core::array::from_fn(|i| {
            let bits = values[i].to_bits();
            let high = (bits >> 32) as u32;
            let magnitude = high & 0x7fffffff;
            let flush = magnitude < 897 << 20;
            // All nonzero results lie within the normal f64 range.
            // The top word also identifies the last bin containing the
            // PS2 maximum. Let exact() resolve that bin and saturation.
            let negative = (high as i32 >> 31) as u32;
            let status = (u32::from(flush) * 0xf)
                | (negative & 0xf0)
                | (u32::from(flush & (magnitude != 0)) * 0xf00)
                | (u32::from(magnitude >= 0x47ffffff) * 0xf000);
            flags[i] = weights[i] & status;
            let raw = ((bits >> 29) as u32).wrapping_sub(896 << 23);
            (high & 0x80000000) | if flush { 0 } else { raw }
        });
        let mac = flags[0] | flags[1] | flags[2] | flags[3];
        (mac & 0xf000 == 0).then_some((lanes, mac as u16))
    }
    #[inline(always)]
    pub fn extreme<const MIN: bool>(x: Quad, y: Quad) -> Quad {
        core::array::from_fn(|l| {
            let (a, b) = (unpack(x[l]), unpack(y[l]));
            if if MIN { a < b } else { a > b } {
                x[l]
            } else {
                y[l]
            }
        })
    }
    #[inline(always)]
    pub fn from_integer<const N: i32>(v: Quad) -> Quad {
        v.map(|v| pack(v as i32 as f64 / (1u32 << N) as f64))
    }
    #[inline(always)]
    pub fn to_integer<const N: i32>(v: Quad) -> Quad {
        v.map(|v| (unpack(v) * (1u32 << N) as f64) as i32 as u32)
    }
    #[inline(always)]
    pub fn clip(x: Quad, w: u32) -> u32 {
        let z = unpack(w).abs();
        (0..3).fold(0, |flags, l| {
            let a = unpack(x[l]);
            flags | (u32::from(a > z) | u32::from(a < -z) << 1) << (l * 2)
        })
    }
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon"))]
#[test]
fn portable_lanes_match_neon() {
    let mut seed = 0x2545_f491u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    const EDGES: [u32; 10] = [
        0,
        1 << 31,
        0x7fffffff,
        u32::MAX,
        0x800000,
        0x7f7fffff,
        0x7f800000,
        0xff800000,
        0x3f800000,
        0x4f000000,
    ];
    let mut quad = || -> [u32; 4] {
        core::array::from_fn(|_| {
            let v = next();
            match v >> 29 {
                0 => EDGES[(v % 10) as usize],
                1 => v & 0x807fffff,
                2 => v | 0x7f800000,
                3 => (v & 0x80ffffff) | 0x4e000000,
                _ => v,
            }
        })
    };
    let out = |q: host::Quad| {
        let mut v = [0; 4];
        host::store(q, &mut v);
        v
    };
    for _ in 0..50_000 {
        let (x, y, m) = (quad(), quad(), quad());
        let (a, b) = (host::load(&x), host::load(&y));
        let mut bytes = [0u8; 16];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = (x[i / 4] >> (8 * (i % 4))) as u8;
        }
        assert_eq!(out(host::load_bytes(&bytes)), portable::load_bytes(&bytes));
        let (mut p, mut q) = ([0u8; 16], [0u8; 16]);
        host::store_bytes(a, &mut p);
        portable::store_bytes(x, &mut q);
        assert_eq!(p, q);
        assert_eq!(out(host::splat(x[0])), portable::splat(x[0]));
        assert_eq!(
            out(host::select(host::load(&m), a, b)),
            portable::select(m, x, y)
        );
        assert_eq!(out(host::nonzero(a)), portable::nonzero(x));
        assert_eq!(out(host::rotate(a)), portable::rotate(x));
        assert_eq!(out(host::yzxy(a)), portable::yzxy(x));
        assert_eq!(out(host::zxyz(a)), portable::zxyz(x));
        assert_eq!(out(host::magnitude(a)), portable::magnitude(x));
        assert_eq!(
            out(host::extreme::<true>(a, b)),
            portable::extreme::<true>(x, y),
            "{x:08x?} {y:08x?}"
        );
        assert_eq!(
            out(host::extreme::<false>(a, b)),
            portable::extreme::<false>(x, y),
            "{x:08x?} {y:08x?}"
        );
        assert_eq!(
            out(host::from_integer::<0>(a)),
            portable::from_integer::<0>(x)
        );
        assert_eq!(
            out(host::from_integer::<4>(a)),
            portable::from_integer::<4>(x)
        );
        assert_eq!(
            out(host::from_integer::<12>(a)),
            portable::from_integer::<12>(x)
        );
        assert_eq!(
            out(host::from_integer::<15>(a)),
            portable::from_integer::<15>(x)
        );
        assert_eq!(
            out(host::to_integer::<0>(a)),
            portable::to_integer::<0>(x),
            "{x:08x?}"
        );
        assert_eq!(
            out(host::to_integer::<4>(a)),
            portable::to_integer::<4>(x),
            "{x:08x?}"
        );
        assert_eq!(
            out(host::to_integer::<12>(a)),
            portable::to_integer::<12>(x),
            "{x:08x?}"
        );
        assert_eq!(
            out(host::to_integer::<15>(a)),
            portable::to_integer::<15>(x),
            "{x:08x?}"
        );
        assert_eq!(
            host::clip(a, y[3]),
            portable::clip(x, y[3]),
            "{x:08x?} {y:08x?}"
        );
        let _ = portable::load(&x);
        portable::store(x, &mut [0; 4]);
        if let Some(fast) = portable::arithmetic::<ADD>(x, y, x, WEIGHTS[15], false) {
            assert_eq!(fast, exact::<ADD>(x, y, x, 15));
        }
    }
}

#[test]
fn vector_add_and_subtract_ignore_an_operand_beyond_alignment() {
    // Includes the cancelling pair in ps2autotests vu/games/triace.
    let a = [0xb3e2a618, 0x3f800000, 0x3f800000, 0xbf800000];
    let b = [0x42546666, 0xb3000000, 0xb3800000, 0x33000000];
    let expected = [0x42546666, 0x3f800000, 0x3f7fffff, 0xbf800000];
    let acc = [0; 4];
    assert_eq!(exact::<ADD>(a, b, acc, 15), (expected, 0x10));
    assert_eq!(exact::<ADD>(b, a, acc, 15), (expected, 0x10));
    let negated = b.map(|x| x ^ 0x80000000);
    assert_eq!(exact::<SUB>(a, negated, acc, 15), (expected, 0x10));
    if let Some((bits, flags)) =
        arithmetic::<ADD>(load(&a), load(&b), load(&acc), load(&WEIGHTS[15]), false)
    {
        let mut result = [0; 4];
        store(bits, &mut result);
        assert_eq!((result, flags), (expected, 0x10));
    }
}
#[test]
fn four_lane_arithmetic_matches_exact_bits_and_flags() {
    fn check<const F: u8>(
        x: [u32; 4],
        y: [u32; 4],
        a: [u32; 4],
        mask: u8,
        broadcast: bool,
    ) -> bool {
        let weights = &WEIGHTS[usize::from(mask)];
        let (bits, mac) = exact::<F>(x, y, a, mask);
        if let Some((out, flags)) =
            arithmetic::<F>(load(&x), load(&y), load(&a), load(weights), broadcast)
        {
            let mut actual = [0; 4];
            store(out, &mut actual);
            assert_eq!(flags, mac, "op {F} mask {mask:x}");
            for lane in 0..4 {
                if mask & (8 >> lane) != 0 {
                    assert_eq!(actual[lane], bits[lane], "op {F} mask {mask:x} lane {lane}");
                }
            }
            true
        } else {
            false
        }
    }
    let mut state = 0x98317ea1u32;
    let mut input = || {
        core::array::from_fn(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            match state & 15 {
                0 => 0,
                1 => 1 << 31,
                2 => 1,
                3 => 0x807fffff,
                4 => 0x800000,
                5 => 0x7fffffff,
                6 => 0x7f800000,
                7 => 0xffffffff,
                _ => state,
            }
        })
    };
    for i in 0..8192 {
        let (x, y, a) = (input(), input(), input());
        let mask = (i & 15) as u8;
        check::<ADD>(x, y, a, mask, false);
        check::<SUB>(x, y, a, mask, false);
        check::<MUL>(x, y, a, mask, false);
        check::<MADD>(x, y, a, mask, false);
        check::<MSUB>(x, y, a, mask, false);
        let scalar = [y[0]; 4];
        check::<MUL>(x, scalar, a, mask, true);
        check::<MADD>(x, scalar, a, mask, true);
        check::<MSUB>(x, scalar, a, mask, true);
    }
    let ordinary = [0x3f800000, 0x800000, 0x80000000, 0xbf800000];
    for mask in 0..16 {
        assert!(check::<MUL>(ordinary, ordinary, ordinary, mask, false));
        assert!(check::<MSUB>(ordinary, ordinary, ordinary, mask, false));
        let scalar = [0x3f000000; 4];
        assert!(check::<MUL>(ordinary, scalar, ordinary, mask, true));
        assert!(check::<MADD>(ordinary, scalar, ordinary, mask, true));
        assert!(check::<MSUB>(ordinary, scalar, ordinary, mask, true));
    }
    for bits in [0, 1, 0x80000000, 0x807fffff] {
        assert!(check::<MUL>(ordinary, [bits; 4], ordinary, 15, true));
    }
    // Only the low half discards the scalar during add/sub alignment.
    let x = [0x50000000, 0xd0000000, 0x3f800000, 0xbf800000];
    assert!(check::<ADD>(x, [0x3f800000; 4], ordinary, 15, true));
    assert!(check::<SUB>(x, [0x3f800000; 4], ordinary, 15, true));
    // A saturated product requires fallback only when its lane is kept.
    let x = [0x7fffffff, 0x80000000, 0, 0x3f800000];
    assert!(check::<MUL>(x, [0x40000000; 4], ordinary, 7, true));
    assert!(!check::<MUL>(x, [0x40000000; 4], ordinary, 8, true));
}

#[test]
fn portable_add_and_subtract_cover_the_exponent_cutoff_in_both_orders() {
    fn compare<const F: u8>(a: [u32; 4], b: [u32; 4]) {
        if let Some(result) = portable::arithmetic::<F>(a, b, [0; 4], WEIGHTS[15], false) {
            assert_eq!(result, exact::<F>(a, b, [0; 4], 15));
        }
    }
    for x in 0..=255u32 {
        for gap in [0, 1, 23, 24, 25, 26, 127, 255] {
            let y = x.saturating_sub(gap);
            let a = [
                x << 23,
                x << 23 | 0x80000000,
                x << 23 | 0x7fffff,
                x << 23 | 0x807fffff,
            ];
            let b = [
                y << 23 | 0x807fffff,
                y << 23 | 0x7fffff,
                y << 23,
                y << 23 | 0x80000000,
            ];
            compare::<ADD>(a, b);
            compare::<ADD>(b, a);
            compare::<SUB>(a, b);
            compare::<SUB>(b, a);
        }
    }
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon"))]
#[test]
fn neon_pack_distinguishes_flushed_zero_underflow_and_saturation() {
    fn check<const F: u8>(a: [u32; 4], b: [u32; 4], mask: u8) {
        let operands = (load(&a), load(&b));
        if let Some((result, mac)) = arithmetic::<F>(
            operands.0,
            operands.1,
            load(&a),
            load(&WEIGHTS[mask as usize]),
            false,
        ) {
            let (expected, flags) = exact::<F>(a, b, a, mask);
            let mut actual = [0; 4];
            store(result, &mut actual);
            assert_eq!(mac, flags);
            for i in 0..4 {
                if mask & (8 >> i) != 0 {
                    assert_eq!(actual[i], expected[i]);
                }
            }
        }
    }
    for i in 0..=255 {
        let x = i << 23;
        for j in 0..=255 {
            let y = j << 23;
            let a = [x, x | 0x80000000, x | 0x7fffff, x | 0x807fffff];
            let b = [y, y | 0x7fffff, y | 0x80000000, y | 0x807fffff];
            let mask = ((i ^ j) & 15) as u8;
            check::<ADD>(a, b, mask);
            check::<SUB>(a, b, mask);
            check::<MUL>(a, b, 15);
            check::<MADD>(a, b, mask);
            check::<MSUB>(a, b, mask);
        }
    }
}
