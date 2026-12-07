//! Phase 1G at the GPU ports: upload with A0h, submit polygons, read with C0h.
//! No test reads VRAM directly or calls the implementation's color or raster helpers.
//! Hardware references are the SCPH-5501 [09STM], [10DTH] and [11MSK] captures.
//! We reproduce polygon results; using a polygon for a reported rectangle result
//! tests its pixel arithmetic, not the rectangle command.
//! [PSX-SPX]'s `B/2+F/2` is a sum of half intensities, not two truncated integer
//! divisions. Likewise a neutral modulation color (`808080h`) preserves raw
//! RGB555 only without dithering: 10DTH distinguishes 2Ch from 2Dh with it on.
//!
//! [09STM]: https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/09STM.txt
//! [10DTH]: https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/10DTH.txt
//! [11MSK]: https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/11MSK.txt
//! [PSX-SPX]: https://psx-spx.consoledev.net/graphicsprocessingunitgpu/#gpu-misc

use super::{BusFault, Gpu, area, image, no_work, upload_row, xy};

const PAGE: u32 = 0x01c; // (768,256); add depth and ABR separately
const DIRECT: u32 = PAGE | (2 << 7);
const CLUT: u32 = (400 << 6) | 32; // (512,400)
const STP: u16 = 0x8000;

fn open_gpu() -> Gpu {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(1023, 511)]);
    gpu
}

fn corners(x: u32, y: u32, w: u32, h: u32) -> [u32; 4] {
    [xy(x, y), xy(x + w, y), xy(x, y + h), xy(x + w, y + h)]
}

fn packet(op: u32, pos: [u32; 4], rgb: [u32; 4], uv: [u32; 4], page: u32) -> Vec<u32> {
    let mut words = vec![(op << 24) | rgb[0]];
    let attributes = [CLUT, 0xfa00 | page, 0xe6ff, 0xc0ff];
    for i in 0..if op & 8 == 0 { 3 } else { 4 } {
        if i != 0 && op & 0x10 != 0 {
            words.push(0xe100_0000 | rgb[i]); // data, even with a command-like high byte
        }
        words.push(pos[i]);
        if op & 4 != 0 {
            words.push((attributes[i] << 16) | uv[i]);
        }
    }
    words
}

fn strip(op: u32, y: u32, w: u32, color: u32, page: u32) -> Vec<u32> {
    packet(op, corners(0, y, w, 1), [color; 4], [0, w, 0, w], page)
}

fn submit(gpu: &mut Gpu, words: &[u32]) -> u32 {
    words
        .iter()
        .map(|&w| {
            gpu.write_gp0(w)
                .unwrap_or_else(|e| panic!("GP0({:02x}), word {w:08x}: {e:?}", words[0] >> 24))
        })
        .sum()
}

fn read(gpu: &mut Gpu, x: u32, y: u32, w: u32, h: u32) -> Vec<u16> {
    image(gpu, 0xc000_0000, xy(x, y), xy(w, h));
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for _ in 0..(w * h).div_ceil(2) {
        let word = gpu.read_gp0().unwrap();
        pixels.extend([word as u16, (word >> 16) as u16]);
    }
    pixels.truncate((w * h) as usize);
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    pixels
}

// The capture hashes the little-endian 16-bit VRAM pixels, including bit 15.
fn crc32(pixels: &[u16]) -> u32 {
    let mut crc = u32::MAX;
    for byte in pixels.iter().flat_map(|p| p.to_le_bytes()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn gray(t: u16) -> u16 {
    t * 0x421
}

fn blend_channel(bg: u16, fg: u16, mode: u32) -> u16 {
    match mode {
        0 => bg.midpoint(fg), // floor((B+F)/2), not floor(B/2)+floor(F/2)
        1 => (bg + fg).min(31),
        2 => bg.saturating_sub(fg),
        3 => (bg + fg / 4).min(31),
        _ => unreachable!(),
    }
}

#[test]
fn dth_flat_and_gouraud_modulation_match_all_8192_cells_and_the_console_crc() {
    let texels: [u16; 32] = core::array::from_fn(|t| gray(t as u16));
    for op in [0x2c, 0x3c] {
        let mut gpu = open_gpu();
        upload_row(&mut gpu, 768, 256, &texels);
        for c in 0..256 {
            let words = strip(op, c, 32, c * 0x01_01_01, DIRECT);
            assert_eq!(submit(&mut gpu, &words), 32);
        }
        let pixels = read(&mut gpu, 0, 0, 32, 256);
        for (i, &pixel) in pixels.iter().enumerate() {
            let (t, c) = (i % 32, i / 32);
            assert_eq!(
                pixel,
                gray((t * c / 128).min(31) as u16),
                "GP0({op:02x}), texel {t}, color {c}"
            );
        }
        assert_eq!(crc32(&pixels), 0x1537_30d8);
    }
}

#[test]
fn stm_all_four_gouraud_grids_settle_odd_plus_odd_and_both_saturation_limits() {
    let mut gpu = open_gpu();
    let background: [u16; 32] = core::array::from_fn(|x| x as u16); // red only
    let crcs = [0xf5ce_64db, 0x6ad7_2b96, 0xcc58_0881, 0xc13f_b0ea];
    for (mode, crc) in (0..4).zip(crcs) {
        no_work(&mut gpu, &[0xe100_0000 | (mode << 5)]);
        for c in 0..256 {
            upload_row(&mut gpu, 0, c, &background);
            assert_eq!(submit(&mut gpu, &strip(0x3a, c, 32, c, 0)), 32);
        }
        let pixels = read(&mut gpu, 0, 0, 32, 256);
        if mode == 0 {
            // B=5, F=3 -> 4. Truncating the two halves separately would give 3
            // here and CRC E314F787 for the grid, not the captured F5CE64DB.
            assert_eq!(pixels[(3 * 8) * 32 + 5], 4);
        }
        for (i, &pixel) in pixels.iter().enumerate() {
            let (b, c) = ((i % 32) as u16, (i / 32) as u16);
            assert_eq!(
                pixel,
                blend_channel(b, c / 8, mode),
                "ABR {mode}, B{b} C{c}"
            );
        }
        assert_eq!(crc32(&pixels), crc, "09STM Gouraud ABR {mode}");
    }
}

#[test]
fn stm_raw_stp_grids_match_all_four_console_crcs_with_red_against_gray() {
    let mut gpu = open_gpu();
    let texels: [u16; 32] = core::array::from_fn(|t| STP | gray(t as u16));
    upload_row(&mut gpu, 768, 256, &texels);
    let crcs = [0x3716_05e5, 0x3785_fe79, 0x2e09_73ed, 0x1257_3ac5];
    for (mode, crc) in (0..4).zip(crcs) {
        for b in 0..32 {
            upload_row(&mut gpu, 0, b, &[b as u16; 32]);
            let words = strip(0x2f, b, 32, 0x12_34_56, DIRECT | (mode << 5));
            assert_eq!(submit(&mut gpu, &words), 32);
        }
        let pixels = read(&mut gpu, 0, 0, 32, 32);
        for (i, &pixel) in pixels.iter().enumerate() {
            let (b, f) = ((i / 32) as u16, (i % 32) as u16);
            let r = blend_channel(b, f, mode);
            let gb = blend_channel(0, f, mode);
            assert_eq!(
                pixel,
                STP | (gb << 10) | (gb << 5) | r,
                "ABR {mode}, B{b} F{f}"
            );
        }
        assert_eq!(crc32(&pixels), crc, "09STM raw ABR {mode}");
    }
}

#[test]
fn stm_quad_readbacks_match_literal_color_rows_for_each_mode() {
    let mut gpu = open_gpu();
    let plain = [
        [0x2108, 0x318c, 0x4e73, 0x5ef7],
        [0x4210, 0x6318, 0x7fff, 0x7fff],
        [0x0000, 0x0000, 0x1ce7, 0x3def],
        [0x1084, 0x318c, 0x6f7b, 0x7fff],
    ];
    let raw = [
        [0xa108, 0xb18c, 0xce73, 0xdef7],
        [0xc210, 0xe318, 0xffff, 0xffff],
        [0x8000, 0x8000, 0x9ce7, 0xbdef],
        [0x9084, 0xb18c, 0xef7b, 0xffff],
    ];
    // The following modulated values are the 66h rectangle lines of 09STM;
    // we submit 2Eh polygons with the same constant color and texture.
    let modulated = [
        [0x9084, 0xa108, 0xbdef, 0xce73],
        [0xa108, 0xc210, 0xffff, 0xffff],
        [0x8000, 0x8000, 0xbdef, 0xdef7],
        [0x8842, 0xa94a, 0xe739, 0xffff],
    ];
    upload_row(&mut gpu, 768, 256, &[0xc210; 4]);
    for (mode, ((p, r), m)) in (0..4).zip(plain.into_iter().zip(raw).zip(modulated)) {
        for (op, color, expected) in [
            (0x2a, 0x80_80_80, p),
            (0x3a, 0x80_80_80, p),
            (0x2f, 0x12_34_56, r),
            (0x2e, 0x40_40_40, m),
        ] {
            upload_row(&mut gpu, 0, 0, &[0, 0x2108, 0x5ef7, 0x7fff]);
            // For textures the page in UV1, not the old E1 value, selects ABR.
            let old = if op & 4 != 0 { mode ^ 3 } else { mode };
            no_work(&mut gpu, &[0xe100_0000 | (old << 5)]);
            assert_eq!(
                submit(&mut gpu, &strip(op, 0, 4, color, DIRECT | (mode << 5))),
                4
            );
            assert_eq!(
                read(&mut gpu, 0, 0, 4, 1),
                expected,
                "GP0({op:02x}), ABR {mode}"
            );
        }
    }
}

fn red_block(text: &str) -> Vec<u16> {
    text.chars()
        .filter(|&c| c != '/')
        .map(|c| c.to_digit(32).unwrap() as u16)
        .collect()
}

#[test]
fn dth_masks_match_captured_dither_thresholds_and_polygon_command_classes() {
    let mut gpu = open_gpu();
    upload_row(&mut gpu, 768, 256, &[2]); // red = 2
    no_work(&mut gpu, &[0xe100_0200]);
    let block = corners(0, 0, 4, 4);
    // DTH prints only the five-bit red plane in base 32; use red-only inputs.
    for (c, pattern) in [
        (0x00, "0000/0000/0000/0000"),
        (0x01, "0000/0000/0000/0000"),
        (0x03, "0000/0000/0000/0000"),
        (0x04, "0000/0000/0000/0000"),
        (0x05, "0000/0010/0000/1000"),
        (0x07, "0001/1010/0100/1010"),
        (0x08, "0101/1010/0101/1010"),
        (0x0c, "1111/1111/1111/1111"),
        (0x0e, "1111/2121/1111/2121"),
        (0x10, "1212/2121/1212/2121"),
        (0x7c, "ffff/ffff/ffff/ffff"),
        (0x80, "fgfg/gfgf/fgfg/gfgf"),
        (0xf7, "uuuv/vuvu/uvuu/vuvu"),
        (0xf8, "uvuv/vuvu/uvuv/vuvu"),
        (0xfb, "uvvv/vvvv/vvuv/vvvv"),
        (0xfc, "vvvv/vvvv/vvvv/vvvv"),
        (0xff, "vvvv/vvvv/vvvv/vvvv"),
    ] {
        assert_eq!(
            submit(&mut gpu, &packet(0x38, block, [c; 4], [0; 4], 0)),
            16
        );
        assert_eq!(
            read(&mut gpu, 0, 0, 4, 4),
            red_block(pattern),
            "color {c:02x}"
        );
    }
    for (op, color, pattern) in [
        (0x28, 0x0e, "1111/1111/1111/1111"),
        (0x38, 0x0e, "1111/2121/1111/2121"),
        (0x2c, 0x80_80_80, "1212/2121/1212/2121"),
        (0x2c, 0x70_70_70, "1111/2121/1111/2121"),
        (0x2d, 0x80_80_80, "2222/2222/2222/2222"),
        (0x3c, 0x80_80_80, "1212/2121/1212/2121"),
        (0x3d, 0x0e, "2222/2222/2222/2222"), // raw ignores Gouraud colors too
    ] {
        assert_eq!(
            submit(&mut gpu, &packet(op, block, [color; 4], [0; 4], DIRECT)),
            16
        );
        assert_eq!(
            read(&mut gpu, 0, 0, 4, 4),
            red_block(pattern),
            "GP0({op:02x})"
        );
    }
    no_work(&mut gpu, &[0xe100_0000]);
    for (c, value) in [(7, 0), (255, 31)] {
        submit(&mut gpu, &packet(0x38, block, [c; 4], [0; 4], 0));
        assert_eq!(read(&mut gpu, 0, 0, 4, 4), [value; 16]);
    }
}

#[test]
fn dth_uses_destination_coordinates_and_quantizes_the_foreground_before_abr() {
    let mut gpu = open_gpu();
    for (x, offset) in [(1, 0), (0, 1)] {
        no_work(&mut gpu, &[0xe100_0200, 0xe500_0000 | offset]);
        for y in 0..4 {
            upload_row(&mut gpu, 0, y, &[0; 5]);
        }
        assert_eq!(
            submit(
                &mut gpu,
                &packet(0x38, corners(x, 0, 4, 4), [14; 4], [0; 4], 0)
            ),
            16
        );
        assert_eq!(
            read(&mut gpu, 0, 0, 5, 4),
            red_block("01111/01212/01111/01212")
        );
    }
    no_work(&mut gpu, &[0xe500_0000]);
    let block = corners(0, 0, 4, 4);
    let crcs = [0xca1b_b721, 0x6458_96f4, 0x6e8c_946e, 0xf36d_d766];
    for (mode, (r, crc)) in (0..4).zip([9, 18, 2, 12].into_iter().zip(crcs)) {
        for y in 0..4 {
            upload_row(&mut gpu, 0, y, &[10; 4]);
        }
        no_work(&mut gpu, &[0xe100_0200 | (mode << 5)]);
        submit(&mut gpu, &packet(0x3a, block, [0x44; 4], [0; 4], 0));
        let pixels = read(&mut gpu, 0, 0, 4, 4);
        assert_eq!(pixels, [r; 16]);
        assert_eq!(crc32(&pixels), crc, "10DTH ABR {mode}");
    }
    // Extra non-uniform foreground: modulated red=14 dithers to 1 or 2.
    // With B=1, mode 0 returns 1 for both. Dithering an 8-bit blended color
    // instead introduces holes. STP belongs to the texel, not the modulation.
    upload_row(&mut gpu, 768, 256, &[0x8002]);
    for y in 0..4 {
        upload_row(&mut gpu, 0, y, &[1; 4]);
    }
    submit(&mut gpu, &packet(0x3e, block, [0x70; 4], [0; 4], DIRECT));
    assert_eq!(read(&mut gpu, 0, 0, 4, 4), [0x8001; 16]);
}

#[test]
fn msk_untextured_blends_clear_old_stp_but_forcing_a_new_mask_does_not_enable_blending() {
    let mut gpu = open_gpu();
    let background = [0x8421, 0x0421].repeat(4);
    // 11MSK's untextured additive tile gives 0842h over *both* backgrounds.
    // Apply the same color via flat and Gouraud polygons and check all E6 cases.
    for (mask, pair) in (0..4).zip([
        [0x0842, 0x0842],
        [0x8842, 0x8842],
        [0x8421, 0x0842],
        [0x8421, 0x8842],
    ]) {
        for op in [0x2a, 0x3a] {
            no_work(&mut gpu, &[0xe100_0020, 0xe600_0000]);
            upload_row(&mut gpu, 0, 0, &background);
            no_work(&mut gpu, &[0xe600_0000 | mask]);
            submit(&mut gpu, &strip(op, 0, 8, 0x08_08_08, 0));
            assert_eq!(read(&mut gpu, 0, 0, 8, 1), pair.repeat(4));
        }
    }
    // 11MSK's semi-transparent raw sprite with E6 "set", using a polygon.
    // Only the first four texels blend. All eight results have bit 15 set.
    no_work(&mut gpu, &[0xe600_0000]);
    upload_row(&mut gpu, 0, 0, &background);
    upload_row(
        &mut gpu,
        768,
        256,
        &[
            0xc210, 0xc210, 0xc210, 0xc210, 0x4210, 0x4210, 0x4210, 0x4210,
        ],
    );
    no_work(&mut gpu, &[0xe600_0001]);
    submit(&mut gpu, &strip(0x2f, 0, 8, 0, DIRECT));
    assert_eq!(
        read(&mut gpu, 0, 0, 8, 1),
        [
            0xa108, 0xa108, 0xa108, 0xa108, 0xc210, 0xc210, 0xc210, 0xc210
        ]
    );
}

#[test]
fn semi_modulated_texels_keep_transparency_stp_and_both_e6_bits_distinct() {
    // Pairs see identical RGB, first without and then with a destination mask.
    // Index zero is a visible color; index 1 is transparent. The red texel
    // 0001h modulates to black but still writes. RGB(9,13,21) with bit 15
    // clear takes the opaque path even if E6 forces bit 15 on the result.
    let palette = [0x55a9, 0, 0x8000, 1, 0xd5a9];
    let bg = [0x39e5, 0xb9e5].repeat(5);
    let rows = [
        [
            0x39e5, 0xb9e5, 0x9ce2, 0x9ce2, 0, 0, 0xc624, 0xc624, 0x5664, 0x5664,
        ],
        [
            0x39e5, 0xb9e5, 0x9ce2, 0x9ce2, 0x8000, 0x8000, 0xc624, 0xc624, 0xd664, 0xd664,
        ],
        [
            0x39e5, 0xb9e5, 0x9ce2, 0xb9e5, 0, 0xb9e5, 0xc624, 0xb9e5, 0x5664, 0xb9e5,
        ],
        [
            0x39e5, 0xb9e5, 0x9ce2, 0xb9e5, 0x8000, 0xb9e5, 0xc624, 0xb9e5, 0xd664, 0xb9e5,
        ],
    ];
    for depth in 0..4 {
        let mut gpu = open_gpu();
        let page = PAGE | (depth << 7);
        upload_row(&mut gpu, 512, 400, &palette);
        match depth {
            0 => upload_row(&mut gpu, 768, 256, &[0x2211, 0x4433, 0]),
            1 => upload_row(&mut gpu, 768, 256, &[0x0101, 0x0202, 0x0303, 0x0404, 0]),
            _ => upload_row(
                &mut gpu,
                768,
                256,
                &[0, 0, 0x8000, 0x8000, 1, 1, 0xd5a9, 0xd5a9, 0x55a9, 0x55a9],
            ),
        }
        for (mask, expected) in (0..4).zip(rows) {
            no_work(&mut gpu, &[0xe600_0000]);
            upload_row(&mut gpu, 0, 0, &bg);
            no_work(&mut gpu, &[0xe600_0000 | mask]);
            assert_eq!(submit(&mut gpu, &strip(0x2e, 0, 10, 0x80_c0_40, page)), 10);
            assert_eq!(
                read(&mut gpu, 0, 0, 10, 1),
                expected,
                "depth {depth}, E6 {mask}"
            );
        }
    }
}

// A 4x4 square whose two halves have *different* RGB and UV planes. All
// gradients are integral so their expected values need no emulator rounding
// convention. Index zero is colored, index 1 transparent and index 2 STP black.
const COLORS: [u32; 4] = [0x50_a0_30, 0x40_70_b0, 0xd0_40_50, 0x90_e0_60];
const UV: [u32; 4] = [0x0101, 0x0105, 0x0501, 0x0909];
const PALETTE: [u16; 16] = [
    0x54f1, 0x0000, 0x8000, 0x940f, 0x2fb8, 0xf813, 0x1709, 0xead6, 0x7c1f, 0x8163, 0x32b4, 0xb7e6,
    0x44df, 0xca2d, 0x7ed2, 0x932a,
];
const BG: u16 = 0xb9e5;

fn texture_index(u: usize, v: usize) -> usize {
    (u + 3 * v) % 16
}

fn install_planes_texture(gpu: &mut Gpu, depth: u32) {
    // Make the 8-bit palette use its tail rather than aliasing a four-bit fetch.
    upload_row(
        gpu,
        if depth == 1 { 512 + 0x90 } else { 512 },
        400,
        &PALETTE,
    );
    for v in 0..8 {
        let idx: [u16; 8] = core::array::from_fn(|u| texture_index(u, v) as u16);
        let words: Vec<u16> = match depth {
            0 => idx
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0] | p[1] << 4 | p[2] << 8 | p[3] << 12)
                .collect(),
            1 => idx
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| (p[0] + 0x90) | ((p[1] + 0x90) << 8))
                .collect(),
            _ => idx.map(|i| PALETTE[usize::from(i)]).to_vec(),
        };
        upload_row(gpu, 768, 256 + v as u32, &words);
    }
}

fn plane_pixel(op: u32, mode: u32, x: usize, y: usize, dither: i32) -> u16 {
    let second = x + y >= 4;
    if second && op & 8 == 0 {
        return BG;
    }
    let weights = if second {
        [0, 4 - y, 4 - x, x + y - 4] // vertices 1, 2, 3
    } else {
        [4 - x - y, x, y, 0] // vertices 0, 1, 2
    };
    let extra = (x + y).saturating_sub(4); // UV3 is (9,9) rather than (5,5)
    let texel = PALETTE[texture_index(1 + x + extra, 1 + y + extra)];
    let textured = op & 4 != 0;
    if textured && texel == 0 {
        return BG;
    }
    let mut out = if textured { texel & STP } else { 0 };
    for lane in 0..3 {
        let colors = COLORS.map(|c| (c >> (8 * lane) & 255) as usize);
        let c = if op & 0x10 == 0 {
            colors[0]
        } else {
            weights
                .iter()
                .zip(colors)
                .map(|(w, c)| w * c)
                .sum::<usize>()
                / 4
        } as u16;
        let t = (texel >> (5 * lane)) & 31;
        let quantize = |n: u16| ((i32::from(n) + dither).clamp(0, 255) / 8) as u16;
        let fg = if !textured {
            if op & 0x10 != 0 { quantize(c) } else { c / 8 }
        } else if op & 1 != 0 {
            t
        } else {
            quantize(t * c / 16)
        };
        let value = if op & 2 != 0 && (!textured || texel & STP != 0) {
            blend_channel((BG >> (5 * lane)) & 31, fg, mode)
        } else {
            fg
        };
        out |= value << (5 * lane);
    }
    out
}

fn check_plane_draw(gpu: &mut Gpu, op: u32, depth: u32, mode: u32, dither: bool) {
    // Offsets independently constrained by 10DTH's per-position thresholds.
    let bias = [
        [-4, 0, -3, 1],
        [2, -2, 3, -1],
        [-3, 1, -4, 0],
        [3, -1, 2, -2],
    ];
    let textured = op & 4 != 0;
    let page = PAGE | (depth << 7) | (mode << 5);
    let old = if textured { (mode ^ 3) << 5 } else { mode << 5 };
    let e1_dither = u32::from(dither) << 9;
    for y in 0..4 {
        upload_row(gpu, 0, y, &[BG; 6]); // guard either side of the draw
    }
    no_work(gpu, &[0xe100_0000 | e1_dither | old]);
    let words = packet(op, corners(1, 0, 4, 4), COLORS, UV, page);
    assert_eq!(submit(gpu, &words), if op & 8 == 0 { 10 } else { 16 });
    assert_eq!(
        gpu.status() & 0x3ff,
        e1_dither | if textured { page } else { old }
    );
    let pixels = read(gpu, 0, 0, 6, 4);
    for (y, row) in pixels.as_chunks::<6>().0.iter().enumerate() {
        assert_eq!((row[0], row[5]), (BG, BG));
        for (x, &p) in row[1..5].iter().enumerate() {
            let d = if dither { bias[y][(1 + x) & 3] } else { 0 };
            assert_eq!(
                p,
                plane_pixel(op, mode, x, y, d),
                "GP0({op:02x}), depth {depth}, ABR {mode}, dither {dither}, ({x},{y})"
            );
        }
    }
}

#[test]
fn all_polygon_commands_draw_their_expected_rgb_uv_planes_at_each_texture_depth() {
    for depth in 0..4 {
        let mut gpu = open_gpu();
        install_planes_texture(&mut gpu, depth);
        for op in 0x20..=0x3f {
            if op & 4 == 0 && depth != 0 {
                continue; // untextured commands have no page/depth word
            }
            for mode in 0..4 {
                for dither in [false, true] {
                    check_plane_draw(&mut gpu, op, depth, mode, dither);
                }
            }
        }
    }
}

#[test]
fn aborting_a_gouraud_modulated_semi_quad_keeps_only_completed_colors() {
    let mut gpu = open_gpu();
    install_planes_texture(&mut gpu, 1);
    let page = PAGE | (1 << 7) | (1 << 5);
    let words = packet(0x3e, corners(0, 0, 4, 4), COLORS, UV, page);
    for n in 1..=words.len() {
        for y in 0..4 {
            upload_row(&mut gpu, 0, y, &[BG; 4]);
        }
        no_work(&mut gpu, &[0xe100_0040]);
        for (i, &w) in words[..n].iter().enumerate() {
            assert_eq!(
                gpu.write_gp0(w),
                Ok(match i {
                    8 => 10,
                    11 => 6,
                    _ => 0,
                })
            );
            assert_eq!(gpu.status() & 0x1ff, if i < 5 { 0x40 } else { page });
            assert_eq!(gpu.status() & (1 << 26) != 0, i == 11);
        }
        gpu.write_gp1(0x0100_0000).unwrap();
        let pixels = read(&mut gpu, 0, 0, 4, 4);
        for (i, p) in pixels.into_iter().enumerate() {
            let (x, y) = (i % 4, i / 4);
            let complete = if x + y < 4 { n >= 9 } else { n == 12 };
            let expected = if complete {
                plane_pixel(0x3e, 1, x, y, 0)
            } else {
                BG
            };
            assert_eq!(p, expected, "packet prefix {n}, ({x},{y})");
        }
    }
}
