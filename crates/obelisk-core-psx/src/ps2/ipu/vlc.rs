//! MPEG-2 variable-length codes (ISO/IEC 13818-2 Annex B). Each table is
//! expanded at compile time into a direct lookup on its longest code. The
//! expansion stops the build if two codes overlap, so every table here is
//! prefix-free by construction.

/// A decoded code: two value bytes and the code length. Length 0 marks a
/// bit pattern that starts no code.
#[derive(Clone, Copy)]
pub(super) struct Entry {
    pub a: u8,
    pub b: u8,
    pub len: u8,
}

/// Code bits, code length, then the entry's two value bytes.
pub(super) type Vlc = (u32, u8, u8, u8);

/// Parses a code written as in the standard, for example `"0000 0011 01"`.
pub(super) const fn vlc(bits: &str, a: u8, b: u8) -> Vlc {
    let s = bits.as_bytes();
    let (mut code, mut len, mut i) = (0u32, 0u8, 0);
    while i < s.len() {
        match s[i] {
            b'0' => {
                code <<= 1;
                len += 1;
            }
            b'1' => {
                code = code << 1 | 1;
                len += 1;
            }
            b' ' => {}
            _ => panic!("a code holds only 0, 1 and spaces"),
        }
        i += 1;
    }
    (code, len, a, b)
}

/// Lays out the codes whose first `zeros` bits are zero and whose remaining
/// bits fit the index. Entries keep the full code length.
const fn expand<const SIZE: usize>(lists: &[&[Vlc]], zeros: u8) -> [Entry; SIZE] {
    let bits = SIZE.trailing_zeros() as u8;
    let mut table = [Entry { a: 0, b: 0, len: 0 }; SIZE];
    let mut l = 0;
    while l < lists.len() {
        let mut i = 0;
        while i < lists[l].len() {
            let (code, len, a, b) = lists[l][i];
            if len > zeros && len - zeros <= bits && code >> (len - zeros) == 0 {
                let shift = bits - (len - zeros);
                let mut j = 0;
                while j < 1 << shift {
                    let k = (code << shift | j) as usize;
                    assert!(table[k].len == 0, "two codes overlap");
                    table[k] = Entry { a, b, len };
                    j += 1;
                }
            }
            i += 1;
        }
        l += 1;
    }
    table
}

pub(super) const INTRA: u8 = 1;
pub(super) const PATTERN: u8 = 2;
pub(super) const BACKWARD: u8 = 4;
pub(super) const FORWARD: u8 = 8;
pub(super) const QUANT: u8 = 16;

/// VDEC reports these two codes instead of an increment.
pub(super) const STUFFING: u8 = 0x22;
pub(super) const ESCAPE: u8 = 0x23;

// Table B.1, macroblock_address_increment.
pub(super) const ADDRESS_CODES: [Vlc; 35] = [
    vlc("1", 1, 0),
    vlc("011", 2, 0),
    vlc("010", 3, 0),
    vlc("0011", 4, 0),
    vlc("0010", 5, 0),
    vlc("0001 1", 6, 0),
    vlc("0001 0", 7, 0),
    vlc("0000 111", 8, 0),
    vlc("0000 110", 9, 0),
    vlc("0000 1011", 10, 0),
    vlc("0000 1010", 11, 0),
    vlc("0000 1001", 12, 0),
    vlc("0000 1000", 13, 0),
    vlc("0000 0111", 14, 0),
    vlc("0000 0110", 15, 0),
    vlc("0000 0101 11", 16, 0),
    vlc("0000 0101 10", 17, 0),
    vlc("0000 0101 01", 18, 0),
    vlc("0000 0101 00", 19, 0),
    vlc("0000 0100 11", 20, 0),
    vlc("0000 0100 10", 21, 0),
    vlc("0000 0100 011", 22, 0),
    vlc("0000 0100 010", 23, 0),
    vlc("0000 0100 001", 24, 0),
    vlc("0000 0100 000", 25, 0),
    vlc("0000 0011 111", 26, 0),
    vlc("0000 0011 110", 27, 0),
    vlc("0000 0011 101", 28, 0),
    vlc("0000 0011 100", 29, 0),
    vlc("0000 0011 011", 30, 0),
    vlc("0000 0011 010", 31, 0),
    vlc("0000 0011 001", 32, 0),
    vlc("0000 0011 000", 33, 0),
    vlc("0000 0001 000", ESCAPE, 0),
    vlc("0000 0001 111", STUFFING, 0),
];

// Tables B.2 to B.4 and the D-picture code, macroblock_type.
pub(super) const I_CODES: [Vlc; 2] = [vlc("1", INTRA, 0), vlc("01", INTRA | QUANT, 0)];
pub(super) const P_CODES: [Vlc; 7] = [
    vlc("1", FORWARD | PATTERN, 0),
    vlc("01", PATTERN, 0),
    vlc("001", FORWARD, 0),
    vlc("0001 1", INTRA, 0),
    vlc("0001 0", FORWARD | PATTERN | QUANT, 0),
    vlc("0000 1", PATTERN | QUANT, 0),
    vlc("0000 01", INTRA | QUANT, 0),
];
pub(super) const B_CODES: [Vlc; 11] = [
    vlc("10", FORWARD | BACKWARD, 0),
    vlc("11", FORWARD | BACKWARD | PATTERN, 0),
    vlc("010", BACKWARD, 0),
    vlc("011", BACKWARD | PATTERN, 0),
    vlc("0010", FORWARD, 0),
    vlc("0011", FORWARD | PATTERN, 0),
    vlc("0001 1", INTRA, 0),
    vlc("0001 0", FORWARD | BACKWARD | PATTERN | QUANT, 0),
    vlc("0000 11", FORWARD | PATTERN | QUANT, 0),
    vlc("0000 10", BACKWARD | PATTERN | QUANT, 0),
    vlc("0000 01", INTRA | QUANT, 0),
];
pub(super) const D_CODES: [Vlc; 1] = [vlc("1", INTRA, 0)];

// Table B.9, coded_block_pattern. Bit 5 selects Y0 and bit 0 selects Cr.
pub(super) const PATTERN_CODES: [Vlc; 64] = [
    vlc("111", 60, 0),
    vlc("1101", 4, 0),
    vlc("1100", 8, 0),
    vlc("1011", 16, 0),
    vlc("1010", 32, 0),
    vlc("1001 1", 12, 0),
    vlc("1001 0", 48, 0),
    vlc("1000 1", 20, 0),
    vlc("1000 0", 40, 0),
    vlc("0111 1", 28, 0),
    vlc("0111 0", 44, 0),
    vlc("0110 1", 52, 0),
    vlc("0110 0", 56, 0),
    vlc("0101 1", 1, 0),
    vlc("0101 0", 61, 0),
    vlc("0100 1", 2, 0),
    vlc("0100 0", 62, 0),
    vlc("0011 11", 24, 0),
    vlc("0011 10", 36, 0),
    vlc("0011 01", 3, 0),
    vlc("0011 00", 63, 0),
    vlc("0010 111", 5, 0),
    vlc("0010 110", 9, 0),
    vlc("0010 101", 17, 0),
    vlc("0010 100", 33, 0),
    vlc("0010 011", 6, 0),
    vlc("0010 010", 10, 0),
    vlc("0010 001", 18, 0),
    vlc("0010 000", 34, 0),
    vlc("0001 1111", 7, 0),
    vlc("0001 1110", 11, 0),
    vlc("0001 1101", 19, 0),
    vlc("0001 1100", 35, 0),
    vlc("0001 1011", 13, 0),
    vlc("0001 1010", 49, 0),
    vlc("0001 1001", 21, 0),
    vlc("0001 1000", 41, 0),
    vlc("0001 0111", 14, 0),
    vlc("0001 0110", 50, 0),
    vlc("0001 0101", 22, 0),
    vlc("0001 0100", 42, 0),
    vlc("0001 0011", 15, 0),
    vlc("0001 0010", 51, 0),
    vlc("0001 0001", 23, 0),
    vlc("0001 0000", 43, 0),
    vlc("0000 1111", 25, 0),
    vlc("0000 1110", 37, 0),
    vlc("0000 1101", 26, 0),
    vlc("0000 1100", 38, 0),
    vlc("0000 1011", 29, 0),
    vlc("0000 1010", 45, 0),
    vlc("0000 1001", 53, 0),
    vlc("0000 1000", 57, 0),
    vlc("0000 0111", 30, 0),
    vlc("0000 0110", 46, 0),
    vlc("0000 0101", 54, 0),
    vlc("0000 0100", 58, 0),
    vlc("0000 0011 1", 31, 0),
    vlc("0000 0011 0", 47, 0),
    vlc("0000 0010 1", 55, 0),
    vlc("0000 0010 0", 59, 0),
    vlc("0000 0001 1", 27, 0),
    vlc("0000 0001 0", 39, 0),
    vlc("0000 0000 1", 0, 0),
];

// Table B.10, motion_code magnitudes. A sign bit follows every nonzero one.
pub(super) const MOTION_CODES: [Vlc; 17] = [
    vlc("1", 0, 0),
    vlc("01", 1, 0),
    vlc("001", 2, 0),
    vlc("0001", 3, 0),
    vlc("0000 11", 4, 0),
    vlc("0000 101", 5, 0),
    vlc("0000 100", 6, 0),
    vlc("0000 011", 7, 0),
    vlc("0000 0101 1", 8, 0),
    vlc("0000 0101 0", 9, 0),
    vlc("0000 0100 1", 10, 0),
    vlc("0000 0100 01", 11, 0),
    vlc("0000 0100 00", 12, 0),
    vlc("0000 0011 11", 13, 0),
    vlc("0000 0011 10", 14, 0),
    vlc("0000 0011 01", 15, 0),
    vlc("0000 0011 00", 16, 0),
];

// Tables B.12 and B.13, dct_dc_size.
pub(super) const LUMA_CODES: [Vlc; 12] = [
    vlc("100", 0, 0),
    vlc("00", 1, 0),
    vlc("01", 2, 0),
    vlc("101", 3, 0),
    vlc("110", 4, 0),
    vlc("1110", 5, 0),
    vlc("1111 0", 6, 0),
    vlc("1111 10", 7, 0),
    vlc("1111 110", 8, 0),
    vlc("1111 1110", 9, 0),
    vlc("1111 1111 0", 10, 0),
    vlc("1111 1111 1", 11, 0),
];
pub(super) const CHROMA_CODES: [Vlc; 12] = [
    vlc("00", 0, 0),
    vlc("01", 1, 0),
    vlc("10", 2, 0),
    vlc("110", 3, 0),
    vlc("1110", 4, 0),
    vlc("1111 0", 5, 0),
    vlc("1111 10", 6, 0),
    vlc("1111 110", 7, 0),
    vlc("1111 1110", 8, 0),
    vlc("1111 1111 0", 9, 0),
    vlc("1111 1111 10", 10, 0),
    vlc("1111 1111 11", 11, 0),
];

// Tables B.14 and B.15, DCT coefficients, as (run, level) before the sign
// bit. Level 0 marks the two codes without a sign: run 0 ends the block and
// run 1 is the escape.
pub(super) const END: (u8, u8) = (0, 0);
const ESC: (u8, u8) = (1, 0);

/// Codes both tables share.
pub(super) const SHARED_CODES: [Vlc; 71] = [
    vlc("0000 01", ESC.0, ESC.1),
    vlc("0000 0001 1100", 3, 3),
    vlc("0000 0001 0010", 4, 3),
    vlc("0000 0001 1110", 6, 2),
    vlc("0000 0001 0101", 7, 2),
    vlc("0000 0001 0001", 8, 2),
    vlc("0000 0001 1111", 17, 1),
    vlc("0000 0001 1010", 18, 1),
    vlc("0000 0001 1001", 19, 1),
    vlc("0000 0001 0111", 20, 1),
    vlc("0000 0001 0110", 21, 1),
    vlc("0000 0000 1011 0", 1, 6),
    vlc("0000 0000 1010 1", 1, 7),
    vlc("0000 0000 1010 0", 2, 5),
    vlc("0000 0000 1001 1", 3, 4),
    vlc("0000 0000 1001 0", 5, 3),
    vlc("0000 0000 1000 1", 9, 2),
    vlc("0000 0000 1000 0", 10, 2),
    vlc("0000 0000 1111 1", 22, 1),
    vlc("0000 0000 1111 0", 23, 1),
    vlc("0000 0000 1110 1", 24, 1),
    vlc("0000 0000 1110 0", 25, 1),
    vlc("0000 0000 1101 1", 26, 1),
    vlc("0000 0000 0111 11", 0, 16),
    vlc("0000 0000 0111 10", 0, 17),
    vlc("0000 0000 0111 01", 0, 18),
    vlc("0000 0000 0111 00", 0, 19),
    vlc("0000 0000 0110 11", 0, 20),
    vlc("0000 0000 0110 10", 0, 21),
    vlc("0000 0000 0110 01", 0, 22),
    vlc("0000 0000 0110 00", 0, 23),
    vlc("0000 0000 0101 11", 0, 24),
    vlc("0000 0000 0101 10", 0, 25),
    vlc("0000 0000 0101 01", 0, 26),
    vlc("0000 0000 0101 00", 0, 27),
    vlc("0000 0000 0100 11", 0, 28),
    vlc("0000 0000 0100 10", 0, 29),
    vlc("0000 0000 0100 01", 0, 30),
    vlc("0000 0000 0100 00", 0, 31),
    vlc("0000 0000 0011 000", 0, 32),
    vlc("0000 0000 0010 111", 0, 33),
    vlc("0000 0000 0010 110", 0, 34),
    vlc("0000 0000 0010 101", 0, 35),
    vlc("0000 0000 0010 100", 0, 36),
    vlc("0000 0000 0010 011", 0, 37),
    vlc("0000 0000 0010 010", 0, 38),
    vlc("0000 0000 0010 001", 0, 39),
    vlc("0000 0000 0010 000", 0, 40),
    vlc("0000 0000 0011 111", 1, 8),
    vlc("0000 0000 0011 110", 1, 9),
    vlc("0000 0000 0011 101", 1, 10),
    vlc("0000 0000 0011 100", 1, 11),
    vlc("0000 0000 0011 011", 1, 12),
    vlc("0000 0000 0011 010", 1, 13),
    vlc("0000 0000 0011 001", 1, 14),
    vlc("0000 0000 0001 0011", 1, 15),
    vlc("0000 0000 0001 0010", 1, 16),
    vlc("0000 0000 0001 0001", 1, 17),
    vlc("0000 0000 0001 0000", 1, 18),
    vlc("0000 0000 0001 0100", 6, 3),
    vlc("0000 0000 0001 1010", 11, 2),
    vlc("0000 0000 0001 1001", 12, 2),
    vlc("0000 0000 0001 1000", 13, 2),
    vlc("0000 0000 0001 0111", 14, 2),
    vlc("0000 0000 0001 0110", 15, 2),
    vlc("0000 0000 0001 0101", 16, 2),
    vlc("0000 0000 0001 1111", 27, 1),
    vlc("0000 0000 0001 1110", 28, 1),
    vlc("0000 0000 0001 1101", 29, 1),
    vlc("0000 0000 0001 1100", 30, 1),
    vlc("0000 0000 0001 1011", 31, 1),
];

/// Table B.14 without the shared codes. The first coefficient of a
/// non-intra block uses "1s" for (0, 1) instead, which the decoder handles.
pub(super) const ZERO_CODES: [Vlc; 42] = [
    vlc("10", END.0, END.1),
    vlc("11", 0, 1),
    vlc("011", 1, 1),
    vlc("0100", 0, 2),
    vlc("0101", 2, 1),
    vlc("0010 1", 0, 3),
    vlc("0011 1", 3, 1),
    vlc("0011 0", 4, 1),
    vlc("0001 10", 1, 2),
    vlc("0001 11", 5, 1),
    vlc("0001 01", 6, 1),
    vlc("0001 00", 7, 1),
    vlc("0000 110", 0, 4),
    vlc("0000 100", 2, 2),
    vlc("0000 111", 8, 1),
    vlc("0000 101", 9, 1),
    vlc("0010 0110", 0, 5),
    vlc("0010 0001", 0, 6),
    vlc("0010 0101", 1, 3),
    vlc("0010 0100", 3, 2),
    vlc("0010 0111", 10, 1),
    vlc("0010 0011", 11, 1),
    vlc("0010 0010", 12, 1),
    vlc("0010 0000", 13, 1),
    vlc("0000 0010 10", 0, 7),
    vlc("0000 0011 00", 1, 4),
    vlc("0000 0010 11", 2, 3),
    vlc("0000 0011 11", 4, 2),
    vlc("0000 0010 01", 5, 2),
    vlc("0000 0011 10", 14, 1),
    vlc("0000 0011 01", 15, 1),
    vlc("0000 0010 00", 16, 1),
    vlc("0000 0001 1101", 0, 8),
    vlc("0000 0001 1000", 0, 9),
    vlc("0000 0001 0011", 0, 10),
    vlc("0000 0001 0000", 0, 11),
    vlc("0000 0001 1011", 1, 5),
    vlc("0000 0001 0100", 2, 4),
    vlc("0000 0000 1101 0", 0, 12),
    vlc("0000 0000 1100 1", 0, 13),
    vlc("0000 0000 1100 0", 0, 14),
    vlc("0000 0000 1011 1", 0, 15),
];

/// Table B.15 without the shared codes. Intra blocks select it with IVF.
pub(super) const ONE_CODES: [Vlc; 42] = [
    vlc("0110", END.0, END.1),
    vlc("10", 0, 1),
    vlc("010", 1, 1),
    vlc("110", 0, 2),
    vlc("0010 1", 2, 1),
    vlc("0111", 0, 3),
    vlc("0011 1", 3, 1),
    vlc("0001 10", 4, 1),
    vlc("0011 0", 1, 2),
    vlc("0001 11", 5, 1),
    vlc("0000 110", 6, 1),
    vlc("0000 100", 7, 1),
    vlc("1110 0", 0, 4),
    vlc("0000 111", 2, 2),
    vlc("0000 101", 8, 1),
    vlc("1111 000", 9, 1),
    vlc("1110 1", 0, 5),
    vlc("0001 01", 0, 6),
    vlc("1111 001", 1, 3),
    vlc("0010 0110", 3, 2),
    vlc("1111 010", 10, 1),
    vlc("0010 0001", 11, 1),
    vlc("0010 0101", 12, 1),
    vlc("0010 0100", 13, 1),
    vlc("0001 00", 0, 7),
    vlc("0010 0111", 1, 4),
    vlc("1111 1100", 2, 3),
    vlc("1111 1101", 4, 2),
    vlc("0000 0010 0", 5, 2),
    vlc("0000 0010 1", 14, 1),
    vlc("0000 0011 1", 15, 1),
    vlc("0000 0011 01", 16, 1),
    vlc("1111 011", 0, 8),
    vlc("1111 100", 0, 9),
    vlc("0010 0011", 0, 10),
    vlc("0010 0010", 0, 11),
    vlc("0010 0000", 1, 5),
    vlc("0000 0011 00", 2, 4),
    vlc("1111 1010", 0, 12),
    vlc("1111 1011", 0, 13),
    vlc("1111 1110", 0, 14),
    vlc("1111 1111", 0, 15),
];

pub(super) static ADDRESS: [Entry; 2048] = expand(&[&ADDRESS_CODES], 0);
pub(super) static I_TYPE: [Entry; 64] = expand(&[&I_CODES], 0);
pub(super) static P_TYPE: [Entry; 64] = expand(&[&P_CODES], 0);
pub(super) static B_TYPE: [Entry; 64] = expand(&[&B_CODES], 0);
pub(super) static D_TYPE: [Entry; 64] = expand(&[&D_CODES], 0);
pub(super) static BLOCK_PATTERN: [Entry; 512] = expand(&[&PATTERN_CODES], 0);
pub(super) static MOTION: [Entry; 1024] = expand(&[&MOTION_CODES], 0);
pub(super) static LUMA_DC: [Entry; 512] = expand(&[&LUMA_CODES], 0);
pub(super) static CHROMA_DC: [Entry; 1024] = expand(&[&CHROMA_CODES], 0);

/// Codes up to 8 bits all hold a 1 within their first six bits. The longer
/// ones start with six zeros and index a second table after them.
pub(super) struct Coefficients {
    short: [Entry; 256],
    long: [Entry; 1024],
}
impl Coefficients {
    const fn new(codes: &[Vlc]) -> Self {
        Self {
            short: expand(&[codes, &SHARED_CODES], 0),
            long: expand(&[codes, &SHARED_CODES], 6),
        }
    }
    fn get(&self, word: u32) -> Entry {
        let top = word >> 16;
        if top >= 0x400 {
            self.short[top as usize >> 8]
        } else {
            self.long[top as usize & 0x3ff]
        }
    }
}
pub(super) static TABLE_ZERO: Coefficients = Coefficients::new(&ZERO_CODES);
pub(super) static TABLE_ONE: Coefficients = Coefficients::new(&ONE_CODES);

/// The next 32 stream bits, MSB first. `used` counts the bits a symbol
/// consumes and `need` the bits it had to see, which an invalid code can
/// exceed. A symbol stands only if the window really held `need` bits.
pub(super) struct Cursor {
    word: u32,
    pub used: u32,
    pub need: u32,
}
impl Cursor {
    pub fn new(word: u32) -> Self {
        Self {
            word,
            used: 0,
            need: 0,
        }
    }
    fn rest(&self) -> u32 {
        self.word.checked_shl(self.used).unwrap_or(0)
    }
    pub fn peek(&mut self, n: u32) -> u32 {
        self.need = self.need.max(self.used + n);
        ((u64::from(self.rest()) << n) >> 32) as u32
    }
    pub fn skip(&mut self, n: u32) {
        self.used += n;
    }
    pub fn take(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }
    /// Looks a code up without consuming it.
    pub fn lookup<const SIZE: usize>(&mut self, table: &[Entry; SIZE]) -> Option<Entry> {
        let bits = SIZE.trailing_zeros();
        let e = table[(u64::from(self.rest()) >> (32 - bits)) as usize];
        self.need = self
            .need
            .max(self.used + if e.len == 0 { bits } else { e.len.into() });
        (e.len != 0).then_some(e)
    }
    pub fn vlc<const SIZE: usize>(&mut self, table: &[Entry; SIZE]) -> Option<Entry> {
        let e = self.lookup(table)?;
        self.skip(e.len.into());
        Some(e)
    }
    /// A DC size code and its differential.
    pub fn dc(&mut self, chroma: bool) -> Option<i32> {
        let size = if chroma {
            self.vlc(&CHROMA_DC)?
        } else {
            self.vlc(&LUMA_DC)?
        }
        .a as u32;
        if size == 0 {
            return Some(0);
        }
        let v = self.take(size) as i32;
        Some(if v < 1 << (size - 1) {
            v + 1 - (1 << size)
        } else {
            v
        })
    }
    /// One run/level pair, or `Some(None)` at the end of the block.
    pub fn coefficient(
        &mut self,
        table: &Coefficients,
        first: bool,
        mpeg1: bool,
    ) -> Option<Option<(u8, i32)>> {
        if first && self.peek(1) == 1 {
            self.skip(1);
            return Some(Some((0, if self.take(1) == 0 { 1 } else { -1 })));
        }
        let e = table.get(self.rest());
        if e.len == 0 {
            self.need = self.need.max(self.used + 16);
            return None;
        }
        self.need = self.need.max(self.used + u32::from(e.len));
        self.skip(e.len.into());
        if e.b != 0 {
            let level = i32::from(e.b);
            return Some(Some((e.a, if self.take(1) == 0 { level } else { -level })));
        }
        if (e.a, e.b) == END {
            return Some(None);
        }
        let run = self.take(6) as u8;
        let level = if mpeg1 {
            match self.take(8) as u8 as i8 {
                0 => self.take(8) as i32,
                -128 => self.take(8) as i32 - 256,
                v => v.into(),
            }
        } else {
            ((self.take(12) << 20) as i32) >> 20
        };
        Some(Some((run, level)))
    }
}
