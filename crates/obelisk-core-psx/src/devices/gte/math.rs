//! Matrix, lighting and interpolation commands. MAC1..3 retain the shifted
//! signed 32-bit results; the separately clamped IRs feed the next stage.

use super::{FLAG, Gte};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
struct Mode {
    shift: u32,
    lm: bool,
}

#[derive(Clone, Copy)]
enum Shading {
    Light,
    Modulate,
    DepthCue,
}

impl Gte {
    pub(super) fn math_command(&mut self, word: u32) -> bool {
        let mode = Mode {
            shift: ((word >> 19) & 1) * 12,
            lm: word & 0x400 != 0,
        };
        let op = word & 0x3f;
        match op {
            0x12 => self.mvmva(word, mode),
            0x0c => {
                let [x, y, z] = self.ir();
                let [a, b, c] = [0, 2, 4].map(|i| i64::from(self.ctrl[i] as i16));
                self.store_vector([b * z - c * y, c * x - a * z, a * y - b * x], mode);
            }
            0x28 => self.store_vector(self.ir().map(|n| n * n), mode),
            0x1e | 0x20 => self.normals(if op == 0x20 { 3 } else { 1 }, Shading::Light, mode),
            0x1b | 0x3f => self.normals(if op == 0x3f { 3 } else { 1 }, Shading::Modulate, mode),
            0x13 | 0x16 => self.normals(if op == 0x16 { 3 } else { 1 }, Shading::DepthCue, mode),
            0x1c => self.light_color(Shading::Modulate, mode),
            0x14 => self.light_color(Shading::DepthCue, mode),
            0x10 | 0x2a => {
                for _ in 0..if op == 0x2a { 3 } else { 1 } {
                    // DPCT consumes the oldest FIFO color before each push.
                    let rgb = self.data[if op == 0x2a { 20 } else { 6 }].to_le_bytes();
                    self.depth_cue([rgb[0], rgb[1], rgb[2]].map(|c| i64::from(c) << 16), mode);
                    self.push_color();
                }
            }
            0x11 | 0x29 => {
                let base = if op == 0x11 {
                    self.ir().map(|i| i << 12)
                } else {
                    self.modulated_color()
                };
                self.depth_cue(base, mode);
                self.push_color();
            }
            0x3d | 0x3e => {
                let k = i64::from(self.data[8] as i16);
                for (i, ir) in self.ir().into_iter().enumerate() {
                    let base = if op == 0x3e {
                        i64::from(self.data[25 + i] as i32) << mode.shift
                    } else {
                        0
                    };
                    self.set_mac_ir(i, base + ir * k, mode.shift, mode.lm);
                }
                self.push_color();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn bias(&self, base: usize) -> [i64; 3] {
        core::array::from_fn(|i| i64::from(self.ctrl[base + i] as i32) << 12)
    }

    fn store_vector(&mut self, v: [i64; 3], mode: Mode) {
        for (i, n) in v.into_iter().enumerate() {
            self.set_mac_ir(i, n, mode.shift, mode.lm);
        }
    }

    fn transform(&mut self, m: [[i64; 3]; 3], v: [i64; 3], bias: [i64; 3], mode: Mode) {
        let result = self.matrix_product(m, v, bias);
        self.store_vector(result, mode);
    }

    pub(super) fn matrix_product(
        &mut self,
        m: [[i64; 3]; 3],
        v: [i64; 3],
        bias: [i64; 3],
    ) -> [i64; 3] {
        // Every matrix and vector component is signed 16-bit, including
        // MVMVA's reserved matrix. This bounds all three partial sums
        // without recomputing their products on the host.
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon")
            && bias
                .iter()
                .all(|b| b.unsigned_abs() < (1 << 43) - 3 * (1 << 30))
        {
            return unsafe { neon_product(m, v, bias) };
        }
        core::array::from_fn(|i| self.dot(i, bias[i], m[i], v))
    }

    fn mvmva(&mut self, word: u32, mode: Mode) {
        // Including when v=IR: all rows see the original vector.
        let v = self.vector(((word >> 15) & 3) as usize);
        let m = match (word >> 17) & 3 {
            3 => {
                let r = i64::from(self.data[6] as u8) << 4;
                let rt13 = i64::from(self.ctrl[1] as i16);
                let rt22 = i64::from(self.ctrl[2] as i16);
                [
                    [-r, r, i64::from(self.data[8] as i16)],
                    [rt13; 3],
                    [rt22; 3],
                ]
            }
            mx => self.matrix(mx as usize * 8),
        };
        let cv = (word >> 13) & 3;
        let bias = match cv {
            0 => self.bias(5),  // TR
            1 => self.bias(13), // BK
            2 => self.bias(21), // FC
            _ => [0; 3],
        };
        if cv == 2 {
            for (i, [x, y, z]) in m.into_iter().enumerate() {
                // FC bug: test the discarded partial sum for MAC overflow and
                // *signed* IR saturation, then start a new sum at column 2.
                let partial = self.mac44(i, bias[i] + x * v[0]);
                self.set_ir(i, (partial >> mode.shift) as i32, false);
                self.set_mac_ir(i, y * v[1] + z * v[2], mode.shift, mode.lm);
            }
        } else {
            self.transform(m, v, bias, mode);
        }
    }

    fn normals(&mut self, count: usize, shading: Shading, mode: Mode) {
        let light = self.matrix(8);
        for n in 0..count {
            self.transform(light, self.vector(n), [0; 3], mode);
            self.light_color(shading, mode);
        }
    }

    fn light_color(&mut self, shading: Shading, mode: Mode) {
        self.transform(self.matrix(16), self.ir(), self.bias(13), mode);
        match shading {
            Shading::Light => {}
            Shading::Modulate => self.store_vector(self.modulated_color(), mode),
            Shading::DepthCue => self.depth_cue(self.modulated_color(), mode),
        }
        self.push_color();
    }

    fn modulated_color(&self) -> [i64; 3] {
        let rgb = self.data[6].to_le_bytes();
        let ir = self.ir();
        core::array::from_fn(|i| (i64::from(rgb[i]) * ir[i]) << 4)
    }

    fn depth_cue(&mut self, base: [i64; 3], mode: Mode) {
        let far = self.bias(21);
        let k = i64::from(self.data[8] as i16);
        for (i, b) in base.into_iter().enumerate() {
            // FC-base uses the command shift but signed IR limits even when
            // lm=1. The original, unshifted base survives this intermediate.
            let delta = self.mac44(i, far[i] - b);
            self.set_ir(i, (delta >> mode.shift) as i32, false);
            let step = i64::from(self.data[9 + i] as i16);
            self.set_mac_ir(i, b + k * step, mode.shift, mode.lm);
        }
    }

    fn push_color(&mut self) {
        let mut rgb = self.data[6] & 0xff00_0000; // CODE always comes from RGBC.
        for i in 0..3 {
            let c = (self.data[25 + i] as i32) >> 4;
            let byte = c.clamp(0, 255);
            if c != byte {
                self.ctrl[FLAG] |= 1 << (21 - i);
            }
            rgb |= (byte as u32) << (8 * i);
        }
        self.data.copy_within(21..23, 20);
        self.data[22] = rgb;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon_product(m: [[i64; 3]; 3], v: [i64; 3], bias: [i64; 3]) -> [i64; 3] {
    use core::arch::aarch64::*;
    let mut lo = unsafe { vld1q_s64(bias.as_ptr()) };
    let mut hi = vdupq_n_s64(bias[2]);
    for (i, scalar) in v.into_iter().enumerate() {
        let column = [m[0][i] as i16, m[1][i] as i16, m[2][i] as i16, 0];
        // Four signed lanes fit the stack array. Widen each product
        // before adding, since the sum need not fit in 32 bits.
        let products = vmull_n_s16(unsafe { vld1_s16(column.as_ptr()) }, scalar as i16);
        lo = vaddw_s32(lo, vget_low_s32(products));
        hi = vaddw_s32(hi, vget_high_s32(products));
    }
    [
        vgetq_lane_s64::<0>(lo),
        vgetq_lane_s64::<1>(lo),
        vgetq_lane_s64::<0>(hi),
    ]
}
