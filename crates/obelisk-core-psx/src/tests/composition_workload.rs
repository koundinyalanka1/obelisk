use super::indexed_workload;

pub(super) const READBACK_WORDS: usize = 11;

#[derive(Clone, Copy)]
pub(super) struct Field {
    pub(super) upload: u32, // the original two direct-color texels
    pub(super) front_command: u32,
    composed: [u32; 2],
}

impl Field {
    const fn new(upload: u32, front_command: u32, composed: [u32; 2]) -> Self {
        Self {
            upload,
            front_command,
            composed,
        }
    }

    pub(super) fn expected_readback(self, alternate_clut: bool) -> [u32; READBACK_WORDS] {
        let [source, raw, a4, b4, a8, b8] =
            indexed_workload::expected_readback(self.upload, alternate_clut);
        let [back, overlap] = self.composed;
        let line = 0x03e0_0000 | (self.upload & 31);
        [
            source, raw, a4, b4, a8, b8, back, overlap, source, line, source,
        ]
    }

    pub(super) fn line_command(self) -> u32 {
        0x5000_0000 | ((self.upload & 31) << 3)
    }
}

// The first two pixels retain the modulated back texel (including its STP).
// The final pair adds the tinted STP foreground to the back at X=142, but
// takes the non-STP foreground alone at X=143, where its tint is halfway
// between the first two vertex colors. Dither at X=140..143, Y=0 is
// [-4, 0, -3, 1] before quantization; ABR=1 adds after quantization.
pub(super) const WARM: Field = Field::new(0x8000_7c1f, 0x3650_7858, [0x8000_8000, 0x1e89_c5ca]);
pub(super) const MEASURED: [Field; 4] = [
    Field::new(0x83e0_001f, 0x3670_603c, [0x8280_8280, 0x2228_e3e7]),
    Field::new(0x2468_1357, 0x3656_3870, [0x1827_1826, 0x1d8a_e0f3]),
    Field::new(0x7c00_7fff, 0x364c_7460, [0x5c00_5800, 0x1e69_fdcb]),
    Field::new(0xaaaa_5555, 0x3664_4254, [0x9da8_9da8, 0x21a9_f292]),
];

pub(super) fn packets() -> [[u32; 9]; 2] {
    let x = indexed_workload::READ_X + 12; // immediately after both raw indexed quads
    let back_page = (2 << 7) | (indexed_workload::READ_X / 64);
    [
        // A 4x1 flat quad with constant UV=(1,0) samples the high halfword of the live upload.
        [
            0x2c60_5570,
            x,
            1,
            x + 4,
            (back_page << 16) | 1,
            (1 << 16) | x,
            1,
            (1 << 16) | (x + 4),
            1,
        ],
        // The Gouraud triangle covers the right half of the back quad. Reinterpret the
        // immutable source at (512,256) as 0xf210 (blend) and 0x2bad (replace).
        [
            WARM.front_command,
            x + 2,
            0,
            0x0070_3860,
            x + 4,
            0x0138_0002, // direct page (512,256), additive blend, U=2
            0x0038_7848,
            (1 << 16) | (x + 2),
            0,
        ],
    ]
}
