//! Prediction shared by SPU voices and the optical drive's XA decoder.

#[derive(Clone, Copy)]
pub struct AdpcmFilter {
    shift: u8,
    recent: i32,
    older: i32,
}

impl AdpcmFilter {
    pub fn new(header: u8) -> Self {
        let shift = header & 15;
        let (recent, older) = match (header >> 4) & 7 {
            1 => (60, 0),
            2 => (115, -52),
            3 => (98, -55),
            4 => (122, -60),
            _ => (0, 0),
        };
        Self {
            shift: if shift > 12 { 9 } else { shift },
            recent,
            older,
        }
    }

    /// The signed residual occupies the most significant bits of the input.
    pub fn decode(self, residual: i16, recent: i16, older: i16) -> i16 {
        let predicted = i32::from(recent) * self.recent + i32::from(older) * self.older;
        let value = i32::from(residual >> self.shift) + ((predicted + 32) >> 6);
        value.clamp(-32768, 32767) as i16
    }
}
