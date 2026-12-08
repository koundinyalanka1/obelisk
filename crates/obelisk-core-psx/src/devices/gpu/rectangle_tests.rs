use super::*;

// SCPH-5501, gpuraster_safe/05REC, 28 September 2026.
// https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gpuraster_safe/05REC.txt
#[test]
fn direct_sprite_gpuread_matches_console_crcs() {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(255, 239)]);
    for v in 0..32 {
        let row: [u16; 256] = core::array::from_fn(|u| 0x4000 | (v << 8) | u as u16);
        upload_row(&mut gpu, 512, 256 + u32::from(v), &row);
    }
    for (op, w, h, uv, flips, crc) in [
        (0x65, 8, 8, 0, 0, 0xff2aa940),
        (0x65, 8, 8, 0, 1, 0xa11de670),
        (0x65, 16, 2, 1, 0, 0x4cf60f65),
        (0x65, 16, 1, 3, 0, 0xdb02b679),
        (0x65, 16, 1, 252, 0, 0x24d2bea4),
        (0x65, 16, 1, 8, 1, 0xdd34fc8d),
        (0x75, 8, 8, 0x109, 0, 0x2e2918c4),
        (0x7d, 16, 16, 0x1010, 0, 0x2bb2c2fc),
        (0x7d, 16, 16, 0x1010, 3, 0x6bbe81f0),
    ] {
        no_work(&mut gpu, &[0xe100_0118 | (flips << 12)]);
        let packet = [op << 24, xy(32, 32), uv, xy(w, h)];
        assert_eq!(
            submit(&mut gpu, &packet[..if op == 0x65 { 4 } else { 3 }]),
            w * h
        );
        // 05REC reads a single 8-pixel row for the fixed 75h command.
        let read_height = if op == 0x75 { 1 } else { h };
        assert_eq!(
            crc32(&read(&mut gpu, 32, 32, w, read_height)),
            crc,
            "op {op:x}, uv {uv:x}"
        );
        assert_eq!(gpu.status() & 0x1fff, 0x118);
    }
    for mode in [0x118, 0x1118] {
        no_work(&mut gpu, &[0xe100_0000 | mode]);
        assert_eq!(submit(&mut gpu, &[0x6d00_0000, xy(64, 32), 0x109]), 1);
        assert_eq!(crc32(&read(&mut gpu, 64, 32, 2, 1)), 0x2d147761);
    }
}

#[test]
fn indexed_sprites_repeat_the_last_texel_at_the_captured_line_boundaries() {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(255, 239)]);
    for (page, source, palette_base, expected) in [
        (
            0x018,
            &[0x3210, 0x7654, 0xba98, 0xfedc, 0x3210][..],
            0x2000,
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15],
        ),
        (
            0x098,
            &[
                0x4140, 0x4342, 0x4544, 0x4746, 0x4948, 0x4b4a, 0x4d4c, 0x4f4e, 0x5150,
            ][..],
            0x1000,
            [
                0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x47, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e,
                0x4f, 0x4f,
            ],
        ),
    ] {
        upload_row(&mut gpu, 512, 256, source);
        let palette: [u16; 256] = core::array::from_fn(|i| palette_base | i as u16);
        upload_row(&mut gpu, 0, 400, &palette);
        no_work(&mut gpu, &[0x0100_0000, 0xe100_0000 | page]);
        assert_eq!(
            submit(&mut gpu, &[0x6500_0000, 0, (400 << 22) | 1, xy(16, 1)]),
            16
        );
        assert_eq!(
            read(&mut gpu, 0, 0, 16, 1),
            expected.map(|i| palette_base | i)
        );
    }
}

#[test]
fn every_sprite_packet_draws_only_on_completion_and_can_be_aborted_at_each_prefix() {
    let mut gpu = Gpu::new().unwrap();
    for op in 0x60..=0x7f {
        let size = (op >> 3) & 3;
        let side = [3, 1, 8, 16][size as usize];
        let mut words = vec![(op << 24) | 0x404040, xy(4, 4)];
        if op & 4 != 0 {
            words.push(0);
        }
        if size == 0 {
            words.push(xy(side, side));
        }
        for prefix in 1..=words.len() {
            gpu.reset(crate::devices::raster::Video::RESET);
            no_work(&mut gpu, &[0xe400_0000 | area(63, 63), 0xe100_0308]);
            // Source STP, dither enabled. Uniform texels make any dither visible.
            for row in 0..side {
                upload_row(&mut gpu, 512, row, &[0x801f; 16]);
            }
            let complete = prefix == words.len();
            assert_eq!(
                submit(&mut gpu, &words[..prefix]),
                if complete { side * side } else { 0 }
            );
            assert_eq!(gpu.status() & COMMAND_READY != 0, complete);
            // 01GBS: in direction 2, bit 25 stayed set through a
            // rectangle's words. Both FIFO directions ask for more.
            for direction in [2, 1] {
                gpu.write_gp1(0x0400_0000 | direction).unwrap();
                assert!(gpu.dma_ready(true));
            }
            gpu.write_gp1(0x0100_0000).unwrap();
            let pixel = match op & 7 {
                0 | 1 => 0x2108,
                2 | 3 => 0x1084,
                4 => 0x800f,
                5 => 0x801f,
                6 => 0x8007,
                _ => 0x800f,
            };
            let pixels = read(&mut gpu, 3, 3, side + 2, side + 2);
            for (i, actual) in pixels.into_iter().enumerate() {
                let row = i as u32 / (side + 2);
                let col = i as u32 % (side + 2);
                let inside = (1..=side).contains(&row) && (1..=side).contains(&col);
                assert_eq!(
                    actual,
                    if complete && inside { pixel } else { 0 },
                    "op {op:x}, prefix {prefix}"
                );
            }
        }
    }
}

#[test]
fn rectangle_extents_offset_wrap_and_inclusive_clipping_precede_vram_mirroring() {
    let mut gpu = Gpu::new().unwrap();
    no_work(
        &mut gpu,
        &[
            0xe300_0000 | area(816, 512),
            0xe400_0000 | area(847, 527),
            0xe500_0400,
        ],
    );
    let tile = [0x6000_00ff, xy(0xff30, 512)]; // -208 - 1024 wraps to +816
    for (size, covered) in [
        (xy(1024, 511), 0),
        (xy(1023, 512), 0),
        (xy(1025, 513), 1),
        (xy(32, 16), 512),
    ] {
        no_work(&mut gpu, &tile);
        assert_eq!(gpu.write_now(size), Ok(covered));
    }
    assert!(read(&mut gpu, 816, 0, 32, 16).iter().all(|&p| p == 31));
}

#[test]
fn clipped_sprite_keeps_uv_phase_window_and_protected_destinations() {
    let mut gpu = Gpu::new().unwrap();
    upload_row(
        &mut gpu,
        512 + 8,
        256,
        &[0x101, 0, 0x8000, 0x104, 0x105, 0x106],
    );
    upload_row(&mut gpu, 2, 2, &[0x1111, 0x2222, 0x8333, 0x4444, 0x5555]);
    no_work(
        &mut gpu,
        &[
            0xe300_0000 | area(2, 2),
            0xe400_0000 | area(5, 2),
            0xe100_0118,
            0xe200_0401,
            0xe600_0003,
        ],
    );
    // Clip one column and one row; V wraps from 255 to zero, E2 forces U bit 3.
    assert_eq!(
        submit(&mut gpu, &[0x6500_0000, xy(1, 1), 0xff00, xy(5, 2)]),
        4
    );
    assert_eq!(
        read(&mut gpu, 2, 2, 5, 1),
        [0x1111, 0x8000, 0x8333, 0x8105, 0x5555]
    );
}

#[cfg(not(debug_assertions))]
#[test]
#[ignore = "host GP0 submission and rasterization microbenchmark"]
fn desktop_sprite_microbenchmark() {
    use std::hint::black_box;
    use std::time::{Duration, Instant};

    const DRAWS: u32 = 2048;
    for (side, page) in [(16, 0x018), (64, 0x118)] {
        let mut gpu = Gpu::new().unwrap();
        no_work(
            &mut gpu,
            &[0xe400_0000 | area(255, 239), 0xe100_0000 | page],
        );
        let mut words = vec![0x7d00_0000, xy(32, 32), 400 << 22];
        if side == 16 {
            let palette: [u16; 16] = core::array::from_fn(|i| 0x8000 + i as u16);
            upload_row(&mut gpu, 0, 400, &palette);
            for v in 0..side {
                upload_row(&mut gpu, 512, 256 + v, &[0x3210, 0x7654, 0xba98, 0xfedc]);
            }
        } else {
            words[0] = 0x6500_0000;
            words.push(xy(side, side));
            for v in 0..side {
                let row: [u16; 64] = core::array::from_fn(|u| 0x4000 | (v as u16) << 6 | u as u16);
                upload_row(&mut gpu, 512, 256 + v, &row);
            }
        }
        for clear in [false, true] {
            for _ in 0..8 {
                assert_eq!(submit(&mut gpu, &words), side * side);
            }
            let mut elapsed = Duration::ZERO;
            for _ in 0..DRAWS {
                if clear {
                    no_work(&mut gpu, &[0x0100_0000]);
                }
                let start = Instant::now();
                let work = submit(black_box(&mut gpu), black_box(&words));
                black_box(&gpu);
                elapsed += start.elapsed();
                assert_eq!(work, side * side);
            }
            for (i, actual) in read(&mut gpu, 32, 32, side, side).into_iter().enumerate() {
                let expected = if side == 16 {
                    0x8000 | (i as u16 & 15)
                } else {
                    0x4000 | i as u16
                };
                assert_eq!(actual, expected);
            }
            let cache = if clear { "after GP0(01h)" } else { "repeated" };
            println!(
                "{side}x{side} sprite, {cache}: {:.2} host ns/draw ({DRAWS} draws)",
                elapsed.as_secs_f64() * 1e9 / f64::from(DRAWS)
            );
        }
    }
}
