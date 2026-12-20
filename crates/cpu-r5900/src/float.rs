//! Widen the significand before arithmetic, including biased exponent 255.
//! Converting back discards excess bits instead of rounding to nearest.
pub fn unpack(v: u32) -> f64 {
    let exp = (v >> 23) & 255;
    let sign = (v as u64 >> 31) << 63;
    f64::from_bits(if exp == 0 {
        sign
    } else {
        sign | (((exp + 896) as u64) << 52) | (((v & 0x7fffff) as u64) << 29)
    })
}
pub fn pack(v: f64) -> u32 {
    let bits = v.to_bits();
    let sign = ((bits >> 63) as u32) << 31;
    let exp = ((bits >> 52) & 2047) as i32 - 896;
    sign | match exp {
        ..=0 => 0,
        256.. => 0x7fffffff,
        _ => ((exp as u32) << 23) | ((bits >> 29) as u32 & 0x7fffff),
    }
}
pub fn sqrt(x: f64) -> f64 {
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
    pub(crate) fn floating(&mut self, w: u32) -> Result<(), u8> {
        let d = (w >> 6 & 31) as usize;
        let s = (w >> 11 & 31) as usize;
        let t = (w >> 16 & 31) as usize;
        let op = w & 63;
        // MOV.S also copies packed integer fields between LWC1 and SWC1.
        // Arithmetic conversion would flush small bit patterns to zero.
        if op == 6 {
            self.fpr[d] = self.fpr[s];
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
            2 | 26 => a * b,
            3 | 22 => {
                let div = if op == 22 { sqrt(b) } else { b };
                if op == 22 && b < 0. {
                    self.fcsr |= 0x20040
                }
                if div == 0. {
                    self.fcsr |= if a == 0. { 0x20040 } else { 0x10020 };
                    self.fpr[d] = 0x7fffffff | ((self.fpr[s] ^ self.fpr[t]) & 0x80000000);
                    return Ok(());
                }
                a / div
            }
            4 => {
                if b < 0. {
                    self.fcsr |= 0x20040
                }
                sqrt(b)
            }
            5 => a.abs(),
            7 => -a,
            28 | 30 => acc + a * b,
            29 | 31 => acc - a * b,
            36 => {
                self.fpr[d] = a as i32 as u32;
                return Ok(());
            }
            40 => a.max(b),
            41 => a.min(b),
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
        let bits = pack(result);
        self.fcsr &= !0xc000;
        if result.abs() > unpack(0x7fffffff) {
            self.fcsr |= 0x8010
        }
        if result != 0. && bits << 1 == 0 {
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
