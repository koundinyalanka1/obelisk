//! GS local memory. A surface base counts 256-byte blocks and BW counts
//! 64-pixel units. Return a word and a bit range so high-index textures
//! and 24-bit render targets can alias the very same storage.
#[derive(Debug, Clone, Copy)]
pub struct Surface {
    pub base: usize,
    pub width: usize,
    pub format: u8,
}
impl Surface {
    const DEPTH_XOR: usize = 24 * 64;

    pub fn texture(reg: u64) -> Self {
        Self {
            base: reg as usize & 16383,
            width: (reg >> 14) as usize & 63,
            format: (reg >> 20) as u8 & 63,
        }
    }
    // Each half of BITBLTBUF uses a block pointer and byte-aligned fields.
    pub fn transfer(reg: u64) -> Self {
        Self {
            base: reg as usize & 16383,
            width: (reg >> 16) as usize & 63,
            format: (reg >> 24) as u8 & 63,
        }
    }
    pub fn display(reg: u64) -> Self {
        Self {
            base: (reg as usize & 511) * 32,
            width: (reg >> 9) as usize & 63,
            format: (reg >> 15) as u8 & 31,
        }
    }
    pub fn frame(reg: u64) -> Self {
        Self {
            base: (reg as usize & 511) * 32,
            width: (reg >> 16) as usize & 63,
            format: (reg >> 24) as u8 & 63,
        }
    }
    #[inline]
    pub const fn bits(self) -> usize {
        match self.format {
            1 | 0x31 => 24,
            2 | 10 | 0x32 | 0x3a => 16,
            19 | 27 => 8,
            20 | 36 | 44 => 4,
            _ => 32,
        }
    }
    /// Pixels across and down an 8 KiB page.
    pub(super) const fn page(self) -> (usize, usize) {
        match self.format {
            19 => (128, 64),
            20 => (128, 128),
            _ if self.bits() == 16 => (64, 64),
            _ => (64, 32),
        }
    }
    /// Pixels across and down a 256-byte block.
    pub(super) const fn block(self) -> (usize, usize) {
        match self.format {
            19 => (16, 16),
            20 => (32, 16),
            _ if self.bits() == 16 => (16, 8),
            _ => (8, 8),
        }
    }
    /// Pages from one row of pages to the next, as `address` steps them.
    pub(super) fn pitch(self) -> usize {
        (self.width * 64 / self.page().0).max(1)
    }
    /// The formats that FRAME accepts. The depth formats among them use the
    /// block order of ZBUF.
    pub(super) const fn is_target(self) -> bool {
        matches!(self.format, 0 | 1 | 2 | 10 | 0x30 | 0x31 | 0x32 | 0x3a)
    }
    /// Both surfaces have pixels of 16 bits or more, or the high bits of
    /// such pixels, and equal coordinates select the same word in each.
    pub(super) fn same_words(self, other: Self) -> bool {
        let layout = |format| match format {
            0 | 1 | 27 | 36 | 44 => 0,
            0x30 | 0x31 => 0x30,
            _ => format,
        };
        !matches!(self.format, 19 | 20)
            && (self.base, self.pitch()) == (other.base, other.pitch())
            && layout(self.format) == layout(other.format)
    }
    /// Pixels of a rectangle have different addresses. Its last page is
    /// `across` columns and `down` rows of pages from its first.
    pub(super) fn distinct(self, across: usize, down: usize) -> bool {
        let pitch = self.pitch();
        (down == 0 || across < pitch) && down * pitch + across < 512
    }
    // Each 8 KiB page fits exactly in a 16-bit bit offset. Generate offsets
    // from the reference mapping so texture taps need no variable divisions.
    const fn offsets<const N: usize>(format: u8, width: usize) -> [u16; N] {
        let s = Self {
            base: 0,
            width: 1,
            format,
        };
        let mut offsets = [0; N];
        let mut i = 0;
        while i < N {
            let (word, shift, _) = s.scalar_address(i % width, i / width);
            offsets[i] = (32 * word + shift) as u16;
            i += 1;
        }
        offsets
    }

    // Keep format selection outside hot bilinear taps when known at
    // the call site, including the fixed PSMCT32 palette lookup.
    #[inline(always)]
    pub fn address(self, x: usize, y: usize) -> (usize, usize, u32) {
        static CT32: [u16; 2048] = Surface::offsets(0, 64);
        static CT16: [u16; 4096] = Surface::offsets(2, 64);
        static CT16S: [u16; 4096] = Surface::offsets(10, 64);
        static T8: [u16; 8192] = Surface::offsets(19, 128);
        static T4: [u16; 16384] = Surface::offsets(20, 128);
        let width = self.width.max(1);
        let (page, bits) = match self.format {
            19 => (
                (y >> 6) * (width >> 1).max(1) + (x >> 7),
                T8[(y & 63) * 128 + (x & 127)],
            ),
            20 => (
                (y >> 7) * (width >> 1).max(1) + (x >> 7),
                T4[(y & 127) * 128 + (x & 127)],
            ),
            2 | 10 | 0x32 | 0x3a => {
                let table = if self.format & 8 != 0 { &CT16S } else { &CT16 };
                ((y >> 6) * width + (x >> 6), table[(y & 63) * 64 + (x & 63)])
            }
            _ => ((y >> 5) * width + (x >> 6), CT32[(y & 31) * 64 + (x & 63)]),
        };
        let word = self.base * 64 + page * 2048 + ((bits as usize) >> 5);
        let depth = if self.format & 0x30 == 0x30 {
            Self::DEPTH_XOR
        } else {
            0
        };
        let shift = match self.format {
            27 | 36 => 24,
            44 => 28,
            _ => bits as usize & 31,
        };
        (
            (word ^ depth) & 0xfffff,
            shift,
            u32::MAX >> (32 - self.bits()),
        )
    }

    // FRAME supplies the stride for both surfaces. For matching layouts,
    // undo the depth block permutation and change the base in word units.
    // A 24-bit depth surface also has the 32-bit word layout.
    #[inline(always)]
    pub(super) fn frame_address(
        self,
        x: usize,
        y: usize,
        zb: Self,
        depth: (usize, usize, u32),
    ) -> (usize, usize, u32) {
        debug_assert_eq!(self.width, zb.width);
        let mask = match (self.format, zb.format) {
            (0, 0x30 | 0x31) => u32::MAX,
            (2, 0x32) => 0xffff,
            _ => return self.address(x, y),
        };
        let delta = self.base.wrapping_sub(zb.base).wrapping_mul(64);
        let word = (depth.0 ^ Self::DEPTH_XOR).wrapping_add(delta) & 0xfffff;
        (word, depth.1, mask)
    }

    pub(super) const fn scalar_address(self, x: usize, y: usize) -> (usize, usize, u32) {
        const BLOCK: [usize; 32] = [
            0, 1, 4, 5, 16, 17, 20, 21, 2, 3, 6, 7, 18, 19, 22, 23, 8, 9, 12, 13, 24, 25, 28, 29,
            10, 11, 14, 15, 26, 27, 30, 31,
        ];
        const BLOCK_S: [usize; 32] = [
            0, 2, 16, 18, 1, 3, 17, 19, 8, 10, 24, 26, 9, 11, 25, 27, 4, 6, 20, 22, 5, 7, 21, 23,
            12, 14, 28, 30, 13, 15, 29, 31,
        ];
        let fmt = self.format;
        let indexed = matches!(fmt, 19 | 20);
        let narrow = matches!(fmt, 2 | 10 | 20 | 0x32 | 0x3a);
        let (bw, bh) = if indexed {
            if narrow { (32, 16) } else { (16, 16) }
        } else if narrow {
            (16, 8)
        } else {
            (8, 8)
        };
        let pw = if indexed { 128 } else { 64 };
        let ph = 8192 * 8 / (pw * if indexed || narrow { self.bits() } else { 32 });
        let stride = self.width * 64 / pw;
        let page = (y / ph) * (if stride == 0 { 1 } else { stride }) + x / pw;
        let (bx, by) = (x % pw / bw, y % ph / bh);
        let block = if matches!(fmt, 10 | 0x3a) {
            BLOCK_S[by * 4 + bx]
        } else if narrow {
            BLOCK[bx * 8 + by]
        } else {
            BLOCK[by * 8 + bx]
        };
        let block = (self.base + page * 32 + block) ^ if fmt & 0x30 == 0x30 { 24 } else { 0 };
        let (word, shift) = if indexed {
            let sx = x ^ (((y >> 1 ^ y >> 2) & 1) << 2);
            let word = (y & 12) * 4 + (sx & 1) + (sx & 6) * 2 + (y & 1) * 2;
            // Each 8-pixel group of a column row takes the next byte pair
            // or nibble pair, and the odd row pair takes the second of each.
            let shift = if narrow {
                (x & 24) + (y & 2) * 2
            } else {
                (x & 8) * 2 + (y & 2) * 4
            };
            (word, shift)
        } else {
            let word = (y & 6) * 8 + (x & 1) + (x & 6) * 2 + (y & 1) * 2;
            (
                word,
                match fmt {
                    27 | 36 => 24,
                    44 => 28,
                    _ if narrow => (x & 8) * 2,
                    _ => 0,
                },
            )
        };
        (
            (block * 64 + word) & 0xfffff,
            shift,
            u32::MAX >> (32 - self.bits()),
        )
    }
}
