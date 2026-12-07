use super::{FLAG, Gte};

// UNR seed ROM, including entry 100h used by normalized denominators near
// FFFFh. The rounded quotient can exceed 1FFFFh even without divide overflow.
const UNR: [u8; 257] = {
    let mut rom = [0; 257];
    let mut i = 0;
    while i < rom.len() {
        let half = (0x4_0000 / (0x100 + i)).div_ceil(2);
        rom[i] = half.saturating_sub(0x101) as u8;
        i += 1;
    }
    rom
};

fn quotient(h: u16, z: u16) -> (u32, bool) {
    if u32::from(h) >= 2 * u32::from(z) {
        return (0x1ffff, true);
    }
    let shift = z.leading_zeros();
    let d = u32::from(z) << shift;
    let u = 0x101 + u32::from(UNR[((d - 0x7fc0) >> 7) as usize]);
    let refine = (0x2000080 - d * u) >> 8;
    let reciprocal = (0x80 + refine * u) >> 8;
    let n = (u64::from(h) << shift) * u64::from(reciprocal);
    (((n + 0x8000) >> 16).min(0x1ffff) as u32, false)
}

impl Gte {
    // MAC0 records 32-bit overflow, but consumers (screen, OTZ and IR0)
    // saturate the shifted *wide* result, not the wrapped MAC0 register.
    fn check_mac0(&mut self, value: i64) {
        if value > i64::from(i32::MAX) {
            self.ctrl[FLAG] |= 1 << 16;
        } else if value < i64::from(i32::MIN) {
            self.ctrl[FLAG] |= 1 << 15;
        }
    }

    fn clamp_flag(&mut self, value: i64, lo: i64, hi: i64, bit: u32) -> i64 {
        let clamped = value.clamp(lo, hi);
        if clamped != value {
            self.ctrl[FLAG] |= 1 << bit;
        }
        clamped
    }

    pub(super) fn project(&mut self, word: u32) {
        let count = if word & 63 == 0x30 { 3 } else { 1 };
        let matrix = self.matrix(0);
        let lm = word & 0x400 != 0;
        let shift = ((word >> 19) & 1) * 12;
        for i in 0..count {
            let v = self.vector(i);
            let mut z = 0;
            for (lane, row) in matrix.into_iter().enumerate() {
                let bias = i64::from(self.ctrl[5 + lane] as i32) << 12;
                let acc = self.dot(lane, bias, row, v);
                let mac = (acc >> shift) as i32;
                self.data[25 + lane] = mac as u32;
                if lane == 2 {
                    // RTPS/RTPT's IR3 flag always tests Z in 12-fractional-bit
                    // form with signed limits; the stored IR3 obeys sf AND lm.
                    z = acc >> 12;
                    self.clamp_flag(z, -32768, 32767, 22);
                    self.data[11] = mac.clamp(if lm { 0 } else { -32768 }, 32767) as u32;
                } else {
                    self.set_ir(lane, mac, lm);
                }
            }
            self.data.copy_within(17..20, 16);
            self.data[19] = self.clamp_flag(z, 0, 65535, 18) as u32;
            // H reads sign-extended via CFC2, but the divider uses unsigned H.
            let (n, overflow) = quotient(self.ctrl[26] as u16, self.data[19] as u16);
            self.ctrl[FLAG] |= u32::from(overflow) << 17;
            let n = i64::from(n);
            let mut packed = 0;
            for axis in 0..2 {
                let s = n * i64::from(self.data[9 + axis] as i16)
                    + i64::from(self.ctrl[24 + axis] as i32);
                self.check_mac0(s);
                let screen = self.clamp_flag(s >> 16, -1024, 1023, 14 - axis as u32);
                packed |= u32::from(screen as u16) << (16 * axis);
            }
            self.data.copy_within(13..15, 12);
            self.data[14] = packed;
            if i + 1 == count {
                let depth = n * i64::from(self.ctrl[27] as i16) + i64::from(self.ctrl[28] as i32);
                self.check_mac0(depth);
                self.data[24] = depth as u32;
                self.data[8] = self.clamp_flag(depth >> 12, 0, 4096, 12) as u32;
            }
        }
    }

    pub(super) fn nclip(&mut self) {
        let [a, b, c] = [12, 13, 14].map(|i| {
            let xy = self.data[i];
            [i64::from(xy as i16), i64::from((xy >> 16) as i16)]
        });
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
        self.check_mac0(area);
        self.data[24] = area as u32;
    }

    pub(super) fn average_z(&mut self, four: bool) {
        let start = if four { 16 } else { 17 };
        let sum: u32 = self.data[start..20].iter().sum();
        let scaled = i64::from(self.ctrl[29 + usize::from(four)] as i16) * i64::from(sum);
        self.check_mac0(scaled);
        self.data[24] = scaled as u32;
        self.data[7] = self.clamp_flag(scaled >> 12, 0, 65535, 18) as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reciprocal_at_zero_near_plane_powers_of_two_and_final_rom_entry() {
        for (h, z, n, overflow) in [
            (0, 0, 0x1ffff, true),
            (0, 1, 0, false),
            (1, 1, 0x10000, false),
            (1, 2, 0x8000, false),
            (4, 2, 0x1ffff, true),
            (3, 2, 0x18000, false),
            (0xfe3f, 0x7f20, 0x1ffff, false),
            (0xf015, 0x780b, 0x1ffff, false),
            (0xffff, 0xffff, 0xffff, false),
        ] {
            assert_eq!(quotient(h, z), (n, overflow), "{h:04x}/{z:04x}");
        }
    }
}
