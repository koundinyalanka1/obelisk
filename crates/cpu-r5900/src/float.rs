//! Widen the significand before arithmetic, including biased exponent 255.
//! Most operations truncate. The EE divider has a separate rounding path.
// Move the exponent and fraction together. The two formats differ by
// 29 fraction bits and an exponent bias of 896. Preserve the sign when
// flushing a denormal, and treat PS2 exponent 255 as an ordinary exponent.
#[inline]
pub fn unpack(v: u32) -> f64 {
    let sign = u64::from(v & 0x80000000) << 32;
    let magnitude = u64::from(v & 0x7fffffff);
    let biased = (magnitude << 29) + (896 << 52);
    f64::from_bits(sign | if magnitude < 1 << 23 { 0 } else { biased })
}

#[inline]
pub fn pack(v: f64) -> u32 {
    let bits = v.to_bits();
    let sign = ((bits >> 63) as u32) << 31;
    let magnitude = bits & !(1 << 63);
    let raw = (magnitude >> 29).wrapping_sub(896 << 23);
    sign | if magnitude < 897 << 52 {
        0
    } else {
        raw.min(0x7fffffff) as u32
    }
}
// COP1 recodes Ft, not Fs. Model a discarded low Booth correction:
// a low pair of 10 or 11 selects a negative partial product. Its
// two's-complement +1 can carry into the retained bits only if the
// exact product lands on a 24-bit boundary. Keep the sign independent
// of recoding. This is an approximation of the multiplier reduction.
#[inline]
fn multiply(a: f64, b: f64, ft: u32) -> f64 {
    reduced_product(a, b, ft & 2 != 0)
}

#[inline]
pub(crate) fn reduced_product(a: f64, b: f64, low_correction: bool) -> f64 {
    let product = (a * b).to_bits();
    let unit = 1 << 29;
    let borrow = low_correction && product << 1 != 0 && product & (unit - 1) == 0;
    f64::from_bits(product - u64::from(borrow) * unit)
}

// DIV.S and SQRT.S retain the guard bit when narrowing to 24 bits.
// Keep the extended exponent range and signed flush-to-zero of pack().
// No halfway cases arise for a quotient or root of 24-bit operands.
#[inline]
pub(crate) fn divider(v: f64) -> u32 {
    let raw = v.to_bits();
    let guard = u32::from(raw & (1 << 28) != 0);
    let bits = pack(v);
    let mag = bits & 0x7fffffff;
    if mag == 0 || mag == 0x7fffffff {
        bits
    } else {
        bits + guard
    }
}

// Keep the portable path on targets without a baseline double-precision
// square root. Preserve the widened input, including PS2 exponent 255.
#[inline]
pub fn sqrt(x: f64) -> f64 {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        // SAFETY: the baseline includes Advanced SIMD.
        use core::arch::aarch64::{vdup_n_f64, vget_lane_f64, vsqrt_f64};
        unsafe { vget_lane_f64::<0>(vsqrt_f64(vdup_n_f64(x.abs()))) }
    }
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{_mm_cvtsd_f64, _mm_set_sd, _mm_sqrt_sd};
        // SAFETY: SSE2 is part of the x86-64 baseline.
        unsafe {
            let v = _mm_set_sd(x.abs());
            _mm_cvtsd_f64(_mm_sqrt_sd(v, v))
        }
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    portable_sqrt(x)
}

#[cfg(any(
    test,
    not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon")
    ))
))]
fn portable_sqrt(x: f64) -> f64 {
    let x = x.abs();
    if x == 0. {
        return 0.;
    }
    let mut y = f64::from_bits((x.to_bits() >> 1) + 0x1ff8000000000000);
    for _ in 0..6 {
        y = (y + x / y) * 0.5
    }
    y
}

impl crate::Cpu {
    // CFC1 decodes the high selector bit. The implementation register
    // is read-only. Rounding toward zero and flush mode are fixed.
    #[inline]
    pub(crate) fn read_fcr(&self, reg: usize) -> u32 {
        if reg < 16 {
            0x2e30
        } else {
            (self.fcsr & 0x0083c078) | 0x01000001
        }
    }
    #[inline]
    pub(crate) fn write_fcr(&mut self, reg: usize, value: u32) {
        if reg >= 16 {
            self.fcsr = (value & 0x0083c078) | 0x01000001;
        }
    }
    pub(crate) fn floating(&mut self, w: u32) -> Result<(), u8> {
        self.float_op(w, w & 63)
    }
    /// With a constant `op`, only that operation remains.
    #[inline(always)]
    pub(crate) fn float_op(&mut self, w: u32, op: u32) -> Result<(), u8> {
        let d = (w >> 6 & 31) as usize;
        let s = (w >> 11 & 31) as usize;
        let t = (w >> 16 & 31) as usize;
        // These operations select or modify raw bits. Converting them
        // for arithmetic would lose denormals and conflate signed zeros.
        if matches!(op, 5..=7 | 40 | 41) {
            let (x, y) = (self.fpr[s], self.fpr[t]);
            let key = |v: u32| if v >> 31 != 0 { !v } else { v ^ 0x80000000 };
            self.fpr[d] = match op {
                5 => x & 0x7fffffff,
                6 => x,
                7 => x ^ 0x80000000,
                _ if (key(x) < key(y)) == (op == 41) => x,
                _ => y,
            };
            if op != 6 {
                self.fcsr &= !0xc000;
            }
            return Ok(());
        }
        let a = unpack(self.fpr[s]);
        let b = unpack(self.fpr[t]);
        let acc = unpack(self.acc);
        if w >> 21 & 31 == 20 && op == 32 {
            self.fpr[d] = pack(self.fpr[s] as i32 as f64);
            return Ok(());
        }
        let result = match op {
            0 | 24 => a + b,
            1 | 25 => a - b,
            2 | 26 => multiply(a, b, self.fpr[t]),
            3 | 22 => {
                let div = if op == 22 {
                    unpack(divider(sqrt(b)))
                } else {
                    b
                };
                if op == 22 && b < 0. {
                    self.fcsr |= 0x20040
                }
                if div == 0. {
                    self.fcsr |= if a == 0. { 0x20040 } else { 0x10020 };
                    let sign = if op == 22 {
                        self.fpr[s]
                    } else {
                        self.fpr[s] ^ self.fpr[t]
                    };
                    self.fpr[d] = 0x7fffffff | sign;
                    return Ok(());
                }
                if op == 22 {
                    // RSQRT.S matches separately rounded root and reciprocal
                    // stages followed by a normal truncated multiply.
                    a * unpack(divider(1. / div))
                } else {
                    a / div
                }
            }
            4 => {
                if b < 0. {
                    self.fcsr |= 0x20040
                }
                sqrt(b)
            }
            28 | 30 => acc + multiply(a, b, self.fpr[t]),
            29 | 31 => acc - multiply(a, b, self.fpr[t]),
            36 => {
                self.fpr[d] = a as i32 as u32;
                return Ok(());
            }
            48 | 50 | 52 | 54 => {
                let yes = match op {
                    50 => a == b,
                    52 => a < b,
                    54 => a <= b,
                    _ => false,
                };
                self.fcsr = (self.fcsr & !(1 << 23)) | (u32::from(yes) << 23);
                return Ok(());
            }
            _ => return Err(10),
        };
        let bits = if matches!(op, 3 | 4) {
            divider(result)
        } else {
            pack(result)
        };
        self.fcsr &= !0xc000;
        if result.abs() > unpack(0x7fffffff) {
            self.fcsr |= 0x8010
        }
        // DIV.S can flush a tiny quotient without raising the arithmetic
        // unit's underflow cause or sticky flag.
        if op != 3 && result != 0. && bits << 1 == 0 {
            self.fcsr |= 0x4008
        }
        if matches!(op, 24..=26 | 30 | 31) {
            self.acc = bits
        } else {
            self.fpr[d] = bits
        }
        Ok(())
    }
}

#[test]
fn widening_and_truncation_preserve_signed_zero_and_extended_range() {
    for sign in [0u32, 0x80000000] {
        let sign64 = (sign as u64) << 32;
        for exp in 0..=2047u64 {
            for frac in [0, 1, (1 << 29) - 1, 1 << 29, (1 << 52) - 1] {
                let input = f64::from_bits(sign64 | exp << 52 | frac);
                let expected = match exp {
                    0..=896 => 0,
                    897..=1151 => ((exp - 896) << 23 | frac >> 29) as u32,
                    _ => 0x7fffffff,
                };
                assert_eq!(pack(input), sign | expected);
            }
        }
        for exp in 0..=255u32 {
            for frac in [0, 1, 0x456789, 0x7fffff] {
                let raw = sign | exp << 23 | frac;
                let want = if exp == 0 {
                    0
                } else {
                    u64::from(exp + 896) << 52 | u64::from(frac) << 29
                };
                assert_eq!(unpack(raw).to_bits(), sign64 | want);
                assert_eq!(pack(unpack(raw)), if exp == 0 { sign } else { raw });
            }
        }
    }
}

#[test]
fn packed_square_roots_and_cancellation() {
    for exponent in 0..256 {
        for frac in [0, 1, 0x123456, 0x400000, 0x7ffffe, 0x7fffff] {
            let x = unpack(exponent << 23 | frac);
            for y in [x, -x] {
                assert_eq!(pack(sqrt(y)), pack(portable_sqrt(y)));
                if x != 0. {
                    assert_eq!(pack(1. / sqrt(y)), pack(1. / portable_sqrt(y)));
                }
            }
        }
    }
    // Even ordinary inputs do not permit truncation before accumulation.
    let a = unpack(0x3f800001);
    let b = unpack(0x3f7ffffe);
    assert_eq!(pack(a * b - 1.), 0xa8800000);
    assert_ne!(pack(a * b - 1.), pack(unpack(pack(a * b)) - 1.));
}
