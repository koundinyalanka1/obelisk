// The guest uploads these immutable sources and four palettes once, before enabling interrupts.
// Between fields the test changes the indexed draws' CLUT selectors, not their packed indices.
const SOURCE_X: u32 = 512;
const SOURCE_Y: u32 = 256;
const PALETTE_Y: u32 = 300;
const CLUT8_X: u32 = 256;
pub(super) const READ_X: u32 = 128;
pub(super) const DRAW_X: [usize; 2] = [READ_X as usize + 4, READ_X as usize + 8];

const fn xy(x: u32, y: u32) -> u32 {
    (y << 16) | x
}

pub(super) const SETUP: &[u32] = &[
    0xa000_0000,
    xy(SOURCE_X, SOURCE_Y),
    xy(2, 2),
    0x2bad_f210, // V=0: 4-bit indices 0, 1, 2, 15
    0xff80_100f, // V=1: 8-bit indices 15, 16, 128, 255
    // Two 4-bit CLUTs on successive rows: entries 0..3, then 15.
    0xa000_0000,
    xy(0, PALETTE_Y),
    xy(4, 2),
    0x83e0_001f,
    0x2bad_8000,
    0x801f_7c00,
    0x2bad_4210,
    0xa000_0000,
    xy(15, PALETTE_Y),
    xy(1, 2),
    0x03ff_fc00,
    // The 8-bit CLUTs have distinct selectors from either 4-bit CLUT.
    0xa000_0000,
    xy(CLUT8_X + 15, PALETTE_Y),
    xy(2, 2),
    0x03e0_83ff,
    0x7fe0_fc1f,
    0xa000_0000,
    xy(CLUT8_X + 128, PALETTE_Y),
    xy(1, 2),
    0x4321_1234,
    0xa000_0000,
    xy(CLUT8_X + 255, PALETTE_Y),
    xy(1, 2),
    0x8421_7fff,
];

pub(super) const fn first_uvs(alternate: bool) -> [u32; 2] {
    let row = (PALETTE_Y + alternate as u32) << 6;
    [row << 16, ((row | (CLUT8_X / 16)) << 16) | 0x0100]
}

pub(super) fn quads() -> [[u32; 9]; 2] {
    let uvs = first_uvs(false);
    [0, 1].map(|depth| {
        let x = DRAW_X[depth] as u32;
        let v = (depth as u32) << 8;
        let page = ((depth as u32) << 7) | ((SOURCE_Y / 256) << 4) | (SOURCE_X / 64);
        [
            0x2d00_0000,
            xy(x, 0),
            uvs[depth],
            xy(x + 4, 0),
            (page << 16) | v | 4,
            xy(x, 1),
            v,
            xy(x + 4, 1),
            v | 4,
        ]
    })
}

// GPUREAD returns two direct-color words, two 4-bit draw words and two 8-bit draw words.
// Literal expectations include the looked-up STP bits that the XRGB8888 callback cannot see.
pub(super) fn expected_readback(direct: u32, alternate: bool) -> [u32; 6] {
    let [a, b, c, d] = if alternate {
        [0x801f_7c00, 0x03ff_4210, 0x7fe0_fc1f, 0x8421_4321]
    } else {
        [0x83e0_001f, 0xfc00_8000, 0x03e0_83ff, 0x7fff_1234]
    };
    [direct, direct, a, b, c, d]
}
