use super::*;

// Hand-derived GPUREAD rows, not generated from the sampler. Low halfword = left pixel.
const FOUR: (u32, u32, [u32; 4]) = (
    0x01f,
    0,
    [0x4210_001f, 0xfc00_8000, 0x8000_fc00, 0x001f_4210],
);
const EIGHT: (u32, u32, [u32; 4]) = (
    0x09f,
    1,
    [0x03e0_fc00, 0x7fff_1234, 0x4210_001f, 0xfc00_8000],
);
const FIXTURE_CLUT: u32 = 0x4b3f;
const BG: u32 = 0x4210_4210;

fn open_area(gpu: &mut Gpu) {
    no_work(gpu, &[0xe400_0000 | area(1023, 511)]);
}

fn read_words<const N: usize>(gpu: &mut Gpu, x: u32, y: u32) -> [u32; N] {
    image(gpu, 0xc000_0000, xy(x, y), xy(2 * N as u32, 1));
    let words: [u32; N] = core::array::from_fn(|_| gpu.read_gp0().unwrap());
    assert_eq!(gpu.status() & READ_READY, 0);
    assert_eq!(gpu.read_gp0(), Ok(words[N - 1]));
    words
}

type Vertices = [(u32, u32); 4]; // (packed XY, packed UV)

fn rect((x, y): (u32, u32), (w, h): (u32, u32), (u, v): (u32, u32)) -> Vertices {
    let left = (v << 8) | u;
    let right = (v << 8) | (u + w).min(255);
    [
        (xy(x, y), left),
        (xy(x + w, y), right),
        (xy(x, y + h), left),
        (xy(x + w, y + h), right),
    ]
}

fn packet(op: u32, page: u32, selector: u32, vertices: Vertices) -> Vec<u32> {
    // All four opcodes are raw: even GP0-looking color words must have no effect.
    let mut words = vec![(op << 24) | 0x13_28_47];
    let colors = [0, 0x01ff_ffff, 0xe6ff_0003, 0xc000_0000];
    let upper = [selector, 0xfa00 | page, 0xe2ff, 0x01fe];
    let count = if op & 8 == 0 { 3 } else { 4 };
    for (i, (pos, uv)) in vertices.into_iter().take(count).enumerate() {
        if i != 0 && op & 0x10 != 0 {
            words.push(colors[i]);
        }
        words.extend([pos, (upper[i] << 16) | uv]);
    }
    words
}

fn submit(gpu: &mut Gpu, op: u32, page: u32, selector: u32, vertices: Vertices) -> u32 {
    packet(op, page, selector, vertices)
        .into_iter()
        .map(|w| gpu.write_now(w).unwrap())
        .sum()
}

fn draw_row(gpu: &mut Gpu, page: u32, selector: u32, dst: (u32, u32), uv: (u32, u32), w: u32) {
    assert_eq!(submit(gpu, 0x2d, page, selector, rect(dst, (w, 1), uv)), w);
}

fn check_guarded_row((page, v, expected): (u32, u32, [u32; 4])) {
    let mut gpu = Gpu::new().unwrap();
    open_area(&mut gpu);
    upload_indexed_fixture(&mut gpu);
    for op in [0x25, 0x2d, 0x35, 0x3d] {
        fill(&mut gpu, 0x808080, xy(32, 16), xy(16, 1));
        no_work(&mut gpu, &[0xe100_0701]);
        let words = packet(op, page, FIXTURE_CLUT, rect((36, 16), (8, 1), (0, v)));
        let uv1 = if op & 0x10 != 0 { 5 } else { 4 };
        let uv2 = if op & 0x10 != 0 { 8 } else { 6 };
        for (i, &word) in words.iter().enumerate() {
            // This 1-high first triangle covers the entire top row. A fourth UV
            // finishes the quad but has no additional covered pixels on this geometry.
            assert_eq!(
                gpu.write_now(word),
                Ok(if i == uv2 { 8 } else { 0 }),
                "GP0({op:02x}), word {i}"
            );
            assert_eq!(
                gpu.status() & 0x7ff,
                if i < uv1 { 0x701 } else { 0x600 | page }
            );
            assert_eq!(gpu.status() & COMMAND_READY != 0, i + 1 == words.len());
        }
        let [a, b, c, d] = expected;
        assert_eq!(
            read_words(&mut gpu, 34, 16),
            [BG, a, b, c, d, BG],
            "GP0({op:02x}) page {page:03x}"
        );
    }
}

#[test]
fn four_bit_guarded_row_matches_gpuread_for_all_four_raw_opcodes() {
    check_guarded_row(FOUR);
}

#[test]
fn eight_bit_guarded_row_matches_gpuread_for_all_four_raw_opcodes() {
    check_guarded_row(EIGHT);
}

#[test]
fn aborting_an_indexed_quad_at_each_word_keeps_only_completed_triangles() {
    for (page, v, complete) in [FOUR, EIGHT] {
        let words = packet(0x3d, page, FIXTURE_CLUT, rect((4, 4), (8, 2), (0, v)));
        for reset in [0x0100_0000, 0] {
            let mut gpu = Gpu::new().unwrap();
            upload_indexed_fixture(&mut gpu);
            for n in 1..=words.len() {
                open_area(&mut gpu);
                fill(&mut gpu, 0x808080, xy(0, 4), xy(16, 2));
                no_work(&mut gpu, &[0xe100_0701]);
                for (i, &word) in words[..n].iter().enumerate() {
                    let work = match i {
                        8 => 12,
                        11 => 4,
                        _ => 0,
                    };
                    assert_eq!(gpu.write_now(word), Ok(work));
                }
                gpu.write_gp1(reset).unwrap();
                let expected_mode = if reset == 0 {
                    0
                } else if n < 6 {
                    0x701
                } else {
                    0x600 | page
                };
                assert_eq!(gpu.status() & 0x7ff, expected_mode);
                assert_ne!(gpu.status() & COMMAND_READY, 0);
                let top = if n < 9 { [BG; 4] } else { complete };
                let bottom = if n < 12 {
                    [top[0], top[1], BG, BG]
                } else {
                    complete
                };
                assert_eq!(
                    read_words(&mut gpu, 4, 4),
                    top,
                    "reset {reset:x}, {n} words"
                );
                assert_eq!(
                    read_words(&mut gpu, 4, 5),
                    bottom,
                    "reset {reset:x}, {n} words"
                );
            }
        }
    }
}

#[test]
fn dma_keeps_the_clut_and_page_across_a_node_boundary_at_every_packet_word() {
    use crate::devices::dma::{Dma, Port, Register};

    for (page, v, row) in [FOUR, EIGHT] {
        let mut gpu = Gpu::new().unwrap();
        open_area(&mut gpu);
        upload_indexed_fixture(&mut gpu);
        for op in [0x25, 0x2d, 0x35, 0x3d] {
            fill(&mut gpu, 0x808080, xy(0, 4), xy(16, 2));
            let words = packet(op, page, FIXTURE_CLUT, rect((4, 4), (8, 2), (0, v)));
            // Each linked-list node carries just one word.
            let mut ram = Vec::new();
            for (i, &word) in words.iter().enumerate() {
                let link = if i + 1 == words.len() {
                    0x00ff_ffff
                } else {
                    8 * (i as u32 + 1)
                };
                ram.extend((0x0100_0000 | link).to_le_bytes());
                ram.extend(word.to_le_bytes());
            }
            gpu.write_gp1(0x0400_0002).unwrap();
            let mut dma = Dma::new();
            let mut spu = audio_spu::Spu::new().unwrap();
            let mut mdec = crate::devices::mdec::Mdec::new();
            let mut cd = crate::devices::cdrom::Cdrom::new(crate::devices::cdrom::Tray::Open);
            dma.write(Register::Priority, 8 << 8, u32::MAX);
            dma.write(Register::Control(Port::Gpu), 0x0100_0401, u32::MAX);
            gpu.take_drawn();
            for i in 0..words.len() {
                assert_eq!(
                    dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
                    Ok(Some(9))
                ); // header
                assert_eq!(
                    dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
                    Ok(Some(1))
                );
                // Direction 2 starts each node with an empty FIFO, so let
                // the GPU finish any triangle the word completed.
                gpu.finish();
                if i + 1 != words.len() {
                    assert_eq!(
                        dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
                        Ok(None)
                    ); // CPU turn
                }
            }
            assert!(!dma.armed());
            assert_eq!(dma.read(Register::Address(Port::Gpu)), 0x00ff_ffff);
            let quad = op & 8 != 0;
            assert_eq!(gpu.take_drawn(), if quad { 16 } else { 12 });
            assert_eq!(read_words(&mut gpu, 4, 4), row);
            assert_eq!(
                read_words(&mut gpu, 4, 5),
                if quad { row } else { [row[0], row[1], BG, BG] }
            );
        }
    }
}

#[test]
fn odd_span_preserves_transparency_and_stp_when_cached_colors_modulate_to_black() {
    for page in [PAGE4, PAGE8] {
        let mut gpu = Gpu::new().unwrap();
        open_area(&mut gpu);
        let packed: &[u16] = if page == PAGE4 {
            &[0x3210]
        } else {
            &[0x0100, 0x0302]
        };
        upload_row(&mut gpu, 768, 256, packed);
        upload_row(&mut gpu, 512, 400, &[0, 0x1234, 0x8000, 0xfc00]);
        for y in 4..=6 {
            upload_row(&mut gpu, 2, y, &[0x4210; 6]);
        }

        let draw_black = |gpu: &mut Gpu, y| {
            let mut words = packet(0x2c, page, CLUT_A, rect((3, y), (4, 1), (0, 0)));
            words[0] = 0x2c00_0000;
            for word in words {
                gpu.write_now(word).unwrap();
            }
        };
        draw_black(&mut gpu, 4);
        // Fill changes VRAM without invalidating the incoming texture line.
        fill(&mut gpu, 8, xy(768, 256), xy(16, 1));
        draw_black(&mut gpu, 5);
        // Displace that line with a different tag before sampling it again.
        let alias_v = if page == PAGE4 { 64 } else { 32 };
        draw_row(&mut gpu, page, CLUT_A, (16, 8), (0, alias_v), 1);
        draw_black(&mut gpu, 6);

        // A zero texel skips the destination. Nonzero colors still write
        // black, carrying bit 15 and leaving both outside neighbors intact.
        for y in [4, 5] {
            assert_eq!(read_words(&mut gpu, 2, y), [BG, 0x8000_0000, 0x4210_8000]);
        }
        let tail = if page == PAGE4 { BG } else { 0x0000_4210 };
        assert_eq!(read_words(&mut gpu, 2, 6), [0x0000_4210, tail, BG]);
    }
}

#[test]
fn e6_applies_to_the_palette_color_not_its_index() {
    for (page, _, _) in [FOUR, EIGHT] {
        let mut gpu = Gpu::new().unwrap();
        open_area(&mut gpu);
        upload_indexed_fixture(&mut gpu);
        upload_row(
            &mut gpu,
            960,
            258,
            if page == FOUR.0 {
                &[0xf210]
            } else {
                &[0x0100, 0x0f02]
            },
        );
        for (mask, expected) in [
            (0, [0x1111_001f, 0xfc00_8000]),
            (1, [0x1111_801f, 0xfc00_8000]),
            (2, [0x1111_8333, 0x8444_8000]),
            (3, [0x1111_8333, 0x8444_8000]),
        ] {
            no_work(&mut gpu, &[0xe600_0000]);
            upload_row(&mut gpu, 4, 4, &[0x8333, 0x1111, 0x2222, 0x8444]);
            no_work(&mut gpu, &[0xe600_0000 | mask]);
            draw_row(&mut gpu, page, FIXTURE_CLUT, (4, 4), (0, 2), 4);
            assert_eq!(
                read_words(&mut gpu, 4, 4),
                expected,
                "page {page:03x}, E6 {mask}"
            );
        }
    }
}

fn colors<const N: usize>(base: u16) -> [u16; N] {
    core::array::from_fn(|i| base + i as u16)
}

// Raw SCPH-5501 sprite output, applied to the same sampler through polygons:
// https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/07TPG.txt
#[test]
fn tpg_palette_switch_bit15_and_both_physical_x_wraps_match_captured_pixels() {
    let mut gpu = Gpu::new().unwrap();
    open_area(&mut gpu);
    let clut = 498 << 6;
    upload_row(&mut gpu, 0, 498, &colors::<16>(0x2000));
    upload_row(&mut gpu, 16, 498, &colors::<16>(0x2400));
    upload_row(&mut gpu, 960, 256, &[0x3210, 0x7654, 0xba98, 0xfedc]);
    for (selector, base) in [(clut, 0x2000), (clut + 1, 0x2400), (clut | 0x8000, 0x2000)] {
        draw_row(&mut gpu, FOUR.0, selector, (0, 4), (0, 0), 16);
        assert_eq!(read_words::<8>(&mut gpu, 0, 4), pair_colors(base));
    }

    upload_row(&mut gpu, 0, 496, &colors::<256>(0x1000));
    let clut = 496 << 6;
    upload_row(
        &mut gpu,
        960,
        260,
        &[
            0x4140, 0x4342, 0x4544, 0x4746, 0x4948, 0x4b4a, 0x4d4c, 0x4f4e,
        ],
    );
    for selector in [clut, clut | 0x8000] {
        draw_row(&mut gpu, EIGHT.0, selector, (0, 4), (0, 4), 16);
        assert_eq!(read_words::<8>(&mut gpu, 0, 4), pair_colors(0x1040));
    }
    // The packed page straddles the right edge; the second half stays on row 256.
    upload_row(&mut gpu, 1020, 256, &[0x40fc, 0x40fd, 0x40fe, 0x40ff]);
    upload_row(&mut gpu, 0, 256, &[0x5a00, 0x5a01, 0x5a02, 0x5a03]);
    draw_row(&mut gpu, EIGHT.0, clut, (0, 5), (120, 0), 16);
    assert_eq!(
        read_words(&mut gpu, 0, 5),
        [
            0x1040_10fc,
            0x1040_10fd,
            0x1040_10fe,
            0x1040_10ff,
            0x105a_1000,
            0x105a_1001,
            0x105a_1002,
            0x105a_1003
        ]
    );

    // The capture's 32-pixel palette-wrap row (CRC C9073367). Write the two
    // physical spans separately, so a bug shared with A0 row wrapping can't pass.
    upload_row(&mut gpu, 1008, 499, &colors::<16>(0x7800));
    upload_row(&mut gpu, 0, 499, &colors::<16>(0x7000));
    upload_row(&mut gpu, 960, 256, &linear_bytes::<16>());
    draw_row(&mut gpu, EIGHT.0, (499 << 6) | 63, (0, 6), (0, 0), 32);
    assert_eq!(read_words::<8>(&mut gpu, 0, 6), pair_colors(0x7800));
    assert_eq!(read_words::<8>(&mut gpu, 16, 6), pair_colors(0x7000));
}

fn pair_colors<const N: usize>(base: u32) -> [u32; N] {
    core::array::from_fn(|i| {
        let lo = base + 2 * i as u32;
        lo | ((lo + 1) << 16)
    })
}

fn linear_bytes<const N: usize>() -> [u16; N] {
    core::array::from_fn(|i| u16::from_le_bytes([(2 * i) as u8, (2 * i + 1) as u8]))
}

// 13CLC.txt uses sprites. Compare its published 256x1 GPUREAD CRCs to
// equivalent polygon rows; this doesn't qualify the sprite command or timing.
// https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/13CLC.txt
const PAGE4: u32 = 0x01c; // (768,256)
const PAGE8: u32 = 0x09c;
const CLUT_A: u32 = (400 << 6) | 32; // (512,400)
const CLUT_B: u32 = (401 << 6) | 32;
const CRC_LINEAR8: u32 = 0x7497_cd12;
const CRC_LINEAR4: u32 = 0x1edb_2165;
const CRC_WHITE: u32 = 0x7ef0_08f8;

fn clc_gpu() -> Gpu {
    let mut gpu = Gpu::new().unwrap();
    open_area(&mut gpu);
    upload_row(&mut gpu, 768, 256, &linear_bytes::<128>());
    upload_row(&mut gpu, 512, 400, &colors::<256>(0x4000));
    gpu
}

fn clc_draw(gpu: &mut Gpu, page: u32, clut: u32, y: u32) {
    // UVs are unsigned bytes. End the ramp at U=255 and draw the final
    // pixel separately, never interpreting an endpoint of U=256 as a ramp.
    draw_row(gpu, page, clut, (0, y), (0, 0), 255);
    draw_row(gpu, page, clut, (255, y), (255, 0), 1);
}

fn clc_crc(gpu: &mut Gpu, y: u32) -> u32 {
    let mut crc = u32::MAX;
    for byte in read_words::<128>(gpu, 0, y)
        .into_iter()
        .flat_map(u32::to_le_bytes)
    {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[test]
fn clc_four_to_eight_reloads_the_prefix_but_eight_to_four_reuses_it() {
    let mut gpu = clc_gpu();
    clc_draw(&mut gpu, PAGE4, CLUT_A, 4);
    fill(&mut gpu, 0xff_ffff, xy(512, 400), xy(256, 1));
    clc_draw(&mut gpu, PAGE8, CLUT_A, 5);
    fill(&mut gpu, 0x00_ff00, xy(512, 400), xy(256, 1));
    clc_draw(&mut gpu, PAGE4, CLUT_A, 6);
    assert_eq!(clc_crc(&mut gpu, 4), CRC_LINEAR4);
    assert_eq!(clc_crc(&mut gpu, 5), CRC_WHITE);
    assert_eq!(clc_crc(&mut gpu, 6), CRC_WHITE);

    let mut gpu = clc_gpu();
    clc_draw(&mut gpu, PAGE8, CLUT_A, 4);
    // CLC's A0h overwrite leaves *all* 256 old colors resident.
    upload_row(&mut gpu, 512, 400, &[0x7fff; 256]);
    clc_draw(&mut gpu, PAGE4, CLUT_A, 5);
    clc_draw(&mut gpu, PAGE8, CLUT_A, 6);
    no_work(&mut gpu, &[0x0100_0000]);
    clc_draw(&mut gpu, PAGE8, CLUT_A, 7);
    assert_eq!(clc_crc(&mut gpu, 4), CRC_LINEAR8);
    assert_eq!(clc_crc(&mut gpu, 5), CRC_LINEAR4);
    assert_eq!(clc_crc(&mut gpu, 6), CRC_LINEAR8);
    assert_eq!(clc_crc(&mut gpu, 7), CRC_WHITE);
}

#[test]
fn clc_direct_color_commands_do_not_preload_their_uv0_palette() {
    for (direct, indexed) in [(0x11c, PAGE4), (0x19c, PAGE8)] {
        let mut gpu = clc_gpu();
        draw_row(&mut gpu, direct, CLUT_A, (0, 4), (0, 0), 1);
        fill(&mut gpu, 0xff_ffff, xy(512, 400), xy(256, 1));
        clc_draw(&mut gpu, indexed, CLUT_A, 5);
        // The direct draw used packed bytes 00,01 as one RGB555 word, not a CLUT.
        assert_eq!(read_words(&mut gpu, 0, 4), [0x0000_0100]);
        assert_eq!(clc_crc(&mut gpu, 5), CRC_WHITE);
    }
}

#[test]
fn clc_overlapping_selector_reloads_and_the_256_color_palette_wraps_on_one_row() {
    let mut gpu = clc_gpu();
    clc_draw(&mut gpu, PAGE8, CLUT_A, 4);
    fill(&mut gpu, 0xff_ffff, xy(512, 400), xy(256, 1));
    clc_draw(&mut gpu, PAGE8, CLUT_A, 5);
    clc_draw(&mut gpu, PAGE8, CLUT_A + 1, 6);
    assert_eq!(clc_crc(&mut gpu, 4), CRC_LINEAR8);
    assert_eq!(clc_crc(&mut gpu, 5), CRC_LINEAR8);
    assert_eq!(clc_crc(&mut gpu, 6), 0x8b46_056b); // 240 white + 16 other

    upload_row(&mut gpu, 960, 499, &colors::<64>(0x4000));
    upload_row(&mut gpu, 0, 499, &colors::<192>(0x3000));
    clc_draw(&mut gpu, PAGE8, (499 << 6) | 60, 7);
    assert_eq!(clc_crc(&mut gpu, 7), 0xc4ea_efd5); // CLC's CLUT at X=960
}

#[test]
fn changing_only_the_four_bit_prefix_selector_does_not_evict_the_eight_bit_tail() {
    // Two separately tagged lines, not just a single selector + palette size:
    // https://problemkaputt.de/psxspx-gpu-texture-caching.htm
    let mut gpu = clc_gpu();
    upload_row(&mut gpu, 512, 401, &colors::<16>(0x2400));
    clc_draw(&mut gpu, PAGE8, CLUT_A, 4);
    draw_row(&mut gpu, PAGE4, CLUT_B, (0, 5), (0, 0), 2);
    fill(&mut gpu, 0xff_ffff, xy(512, 400), xy(256, 1));
    clc_draw(&mut gpu, PAGE8, CLUT_A, 6);
    assert_eq!(clc_crc(&mut gpu, 4), CRC_LINEAR8);
    assert_eq!(read_words(&mut gpu, 0, 5), [0x2400_2400]);
    let words = read_words::<128>(&mut gpu, 0, 6);
    assert_eq!(words[..8], [0x7fff_7fff; 8]);
    assert_eq!(words[8..], pair_colors::<120>(0x4010));
}

fn solid_pixel(gpu: &mut Gpu, x: u32, y: u32, bgr: u32) {
    no_work(gpu, &[0x2000_0000 | bgr, xy(x, y), xy(x + 1, y)]);
    assert_eq!(gpu.write_now(xy(x, y + 1)), Ok(1));
}

#[derive(Debug)]
enum CacheEvent {
    None,
    FifoReset,
    Upload,
    Readback,
    PageRoundTrip,
    DepthRoundTrip,
    Clear,
}

#[test]
fn same_address_overwrites_distinguish_texel_only_invalidation_from_a_palette_clear() {
    use CacheEvent::*;
    for page in [PAGE4, PAGE8] {
        for (event, expected) in [
            (None, 0x4000),
            (FifoReset, 0x4000),
            (Upload, 0x4002),
            (Readback, 0x4002),
            (PageRoundTrip, 0x4002),
            (DepthRoundTrip, 0x4002),
            (Clear, 0x7c00),
        ] {
            let mut gpu = clc_gpu();
            draw_row(&mut gpu, page, CLUT_A, (0, 4), (0, 0), 1);
            // Stale texel = index 0; fresh texel = index 2. Stale palette
            // entries are 4000/4002; fresh entries are green/blue. No C0
            // observation is allowed between draws except in the Readback case.
            fill(&mut gpu, 0x00_0010, xy(768, 256), xy(1, 1));
            solid_pixel(&mut gpu, 512, 400, 0x00_ff00);
            solid_pixel(&mut gpu, 514, 400, 0xff_0000);
            match event {
                None => {}
                FifoReset => gpu.write_gp1(0x0100_0000).unwrap(),
                Upload => upload_row(&mut gpu, 512, 400, &[0x03e0, 0x4001, 0x7c00]),
                Readback => assert_eq!(read_words(&mut gpu, 512, 400), [0x4001_03e0]),
                PageRoundTrip => no_work(&mut gpu, &[0xe100_0000 | (page ^ 1), 0xe100_0000 | page]),
                DepthRoundTrip => {
                    no_work(&mut gpu, &[0xe100_0000 | (page ^ 0x80), 0xe100_0000 | page])
                }
                Clear => no_work(&mut gpu, &[0x0100_0000]),
            }
            draw_row(&mut gpu, page, CLUT_A, (1, 4), (0, 0), 1);
            assert_eq!(
                read_words(&mut gpu, 0, 4),
                [(expected << 16) | 0x4000],
                "page {page:03x}, {event:?}"
            );
        }
    }
}

#[test]
fn outside_draw_loads_the_new_palette_but_not_its_packed_texture_line() {
    for page in [PAGE4, PAGE8] {
        let mut gpu = clc_gpu();
        upload_row(&mut gpu, 512, 401, &colors::<256>(0x2400));
        no_work(&mut gpu, &[0xe400_0000 | area(15, 15)]);
        draw_row(&mut gpu, page, CLUT_A, (0, 4), (0, 0), 1);
        assert_eq!(
            submit(
                &mut gpu,
                0x25,
                page,
                CLUT_B,
                rect((40, 40), (1, 1), (64, 0))
            ),
            0
        );
        fill(&mut gpu, 0xff_ffff, xy(512, 401), xy(256, 1));
        fill(&mut gpu, 0x00_ff00, xy(512, 400), xy(256, 1));
        let packed_x = if page == PAGE4 { 784 } else { 800 }; // U=64
        fill(&mut gpu, 0x00_0010, xy(packed_x, 256), xy(1, 1));
        draw_row(&mut gpu, page, CLUT_B, (0, 5), (64, 0), 1);
        draw_row(&mut gpu, page, CLUT_A, (1, 5), (64, 0), 1);
        assert_eq!(read_words(&mut gpu, 0, 4), [0x0000_4000]);
        assert_eq!(read_words(&mut gpu, 0, 5), [0x03e0_2402]);
        assert_eq!(read_words(&mut gpu, 40, 40), [0]);
    }
}

#[test]
fn texels_are_fetched_on_masked_coverage_but_not_for_degenerate_or_aborted_draws() {
    // PSX-SPX: a masked destination still fetches its texel. Don't infer when
    // a degenerate or incomplete packet selects its CLUT from this test.
    enum Draw {
        Masked,
        Degenerate,
        Aborted,
    }
    for page in [PAGE4, PAGE8] {
        for (draw, expected) in [
            (Draw::Masked, 0x4000),
            (Draw::Degenerate, 0x4002),
            (Draw::Aborted, 0x4002),
        ] {
            let mut gpu = clc_gpu();
            upload_row(&mut gpu, 4, 4, &[0x8333]);
            match draw {
                Draw::Masked => {
                    no_work(&mut gpu, &[0xe600_0002]);
                    draw_row(&mut gpu, page, CLUT_A, (4, 4), (0, 0), 1);
                    no_work(&mut gpu, &[0xe600_0000]);
                }
                Draw::Degenerate => {
                    let line = [(xy(4, 4), 0), (xy(5, 5), 0), (xy(6, 6), 0), (0, 0)];
                    assert_eq!(submit(&mut gpu, 0x25, page, CLUT_A, line), 0);
                }
                Draw::Aborted => {
                    let words = packet(0x25, page, CLUT_A, rect((4, 4), (1, 1), (0, 0)));
                    no_work(&mut gpu, &words[..words.len() - 1]); // everything except UV2
                    gpu.write_gp1(0x0100_0000).unwrap();
                }
            }
            fill(&mut gpu, 0x00_0010, xy(768, 256), xy(1, 1));
            draw_row(&mut gpu, page, CLUT_A, (5, 4), (0, 0), 1);
            assert_eq!(read_words(&mut gpu, 4, 4), [(expected << 16) | 0x8333]);
        }
    }
}

#[test]
fn machine_reset_starts_with_no_resident_indexed_colors() {
    for page in [PAGE4, PAGE8] {
        let mut gpu = clc_gpu();
        clc_draw(&mut gpu, page, CLUT_A, 4);
        assert_eq!(
            clc_crc(&mut gpu, 4),
            if page == PAGE4 {
                CRC_LINEAR4
            } else {
                CRC_LINEAR8
            }
        );
        gpu.reset(crate::devices::raster::Video::RESET);
        open_area(&mut gpu);
        // Reuse the same selector, exercising both extremes. Reset VRAM has
        // only transparent palette entries. This is the machine reset contract,
        // not an assumption about the palette contents after GP1(00h) on silicon.
        let packed = if page == PAGE4 { 0x00f0 } else { 0xff00 };
        upload_row(&mut gpu, 768, 256, &[packed]);
        fill(&mut gpu, 0x80_8080, xy(0, 5), xy(16, 1));
        draw_row(&mut gpu, page, CLUT_A, (0, 5), (0, 0), 2);
        assert_eq!(read_words(&mut gpu, 0, 5), [BG]);
    }
}
