use super::*;

fn line_gpu() -> Gpu {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(1023, 511)]);
    gpu
}

// Major-axis minor-coordinate traces from the SCPH-5501 03LIN capture.
// https://psx.wiki/tests/gpu-rasterization/
#[test]
fn coverage_in_each_octant_and_reverse_matches_console_gpuread() {
    let mut gpu = line_gpu();
    for (dx, dy, trace) in [
        (8_i32, 4_i32, "899aabbcc"),
        (4, 8, "8899aabbc"),
        (-4, 8, "877665544"),
        (-8, 4, "cbbaa9988"),
        (-8, -4, "455667788"),
        (-4, -8, "445566778"),
        (4, -8, "cbbaa9988"),
        (8, -4, "877665544"),
        (5, 3, "899aab"),
        (3, 5, "899aab"),
        (0, 0, "8"),
    ] {
        let end = xy((8 + dx) as u32, (8 + dy) as u32);
        for (a, b) in [(xy(8, 8), end), (end, xy(8, 8))] {
            fill(&mut gpu, 0, 0, xy(32, 17));
            assert_eq!(submit(&mut gpu, &[0x4000_00ff, a, b]), trace.len() as u32);
            let mut expected = [0; 17 * 17];
            let x_major = dx.abs() >= dy.abs();
            for (i, digit) in trace.chars().enumerate() {
                let major = (8 + if x_major { dx } else { dy }.min(0)) as usize + i;
                let minor = digit.to_digit(32).unwrap() as usize;
                let (x, y) = if x_major {
                    (major, minor)
                } else {
                    (minor, major)
                };
                expected[y * 17 + x] = 31;
            }
            assert_eq!(read(&mut gpu, 0, 0, 17, 17), expected, "delta ({dx},{dy})");
        }
    }
}

#[test]
fn gouraud_ramps_and_destination_dithering_match_04lns() {
    let mut gpu = line_gpu();
    for (w, h, from, to, crc) in [
        (16, 1, 0, 255, 0xb15ea965),
        (32, 1, 0, 255, 0xf950f6e9),
        (8, 1, 255, 0, 0x5eeadff7),
        (1, 16, 0, 255, 0xb15ea965),
        (16, 6, 0, 255, 0xc97fcaee),
    ] {
        for reverse in [false, true] {
            fill(&mut gpu, 0, 0, xy(32, 16));
            let (a, b, ca, cb) = if reverse {
                (xy(w - 1, h - 1), 0, to, from)
            } else {
                (0, xy(w - 1, h - 1), from, to)
            };
            assert_eq!(submit(&mut gpu, &[0x5000_0000 | ca, a, cb, b]), w.max(h));
            assert_eq!(crc32(&read(&mut gpu, 0, 0, w, h)), crc);
        }
    }
    no_work(&mut gpu, &[0xe100_0200]);
    for y in 0..4 {
        submit(&mut gpu, &[0x5000_0000, xy(0, y), 255, xy(15, y)]);
    }
    assert_eq!(crc32(&read(&mut gpu, 0, 0, 16, 4)), 0x27ef39a3);
    // 40h also dithers. 40h red straddles the 5-bit boundary.
    submit(&mut gpu, &[0x4000_0040, 0, 3]);
    assert_eq!(read(&mut gpu, 0, 0, 4, 1), [7, 8, 7, 8]);
}

#[test]
fn additive_polyline_joints_and_repeated_points_match_04lns() {
    let mut gpu = line_gpu();
    no_work(&mut gpu, &[0xe100_0020]);
    for (positions, crc) in [
        (
            &[xy(1, 1), xy(11, 1), xy(11, 11), xy(1, 11), xy(1, 1)][..],
            0xa278982d,
        ),
        (&[xy(1, 1), xy(6, 1), xy(6, 1), xy(6, 6)][..], 0x3ea60432),
        (&[xy(1, 1), xy(11, 4)][..], 0x87f35582),
    ] {
        fill(&mut gpu, 0, 0, xy(16, 16));
        no_work(&mut gpu, &[0x4a00_0008]);
        submit(&mut gpu, positions);
        no_work(&mut gpu, &[0x5008_5008]);
        assert_eq!(crc32(&read(&mut gpu, 0, 0, 14, 14)), crc);
    }
}

#[test]
fn each_opcode_consumes_only_its_words_and_reset_preserves_completed_segments() {
    let mut gpu = line_gpu();
    for op in 0x40..=0x5f {
        let poly = op & 8 != 0;
        let shaded = op & 16 != 0;
        let mut words = vec![(op << 24) | 0xff, xy(0, 0)];
        if shaded {
            words.push(0x5000_50ff);
        } // required second color, even with terminator bits
        words.push(xy(2, 0));
        let first = words.len();
        if poly {
            if shaded {
                words.push(0xff);
            }
            words.push(0x5002_5002); // flat sentinel; shaded position (2,2)
            if shaded {
                words.push(0x5abc_5def);
            }
        }
        for reset in [0, 0x0100_0000] {
            for prefix in 1..=words.len() {
                fill(&mut gpu, 0, 0, xy(16, 3));
                no_work(&mut gpu, &[0xe400_0000 | area(7, 7), 0xe100_0020]);
                gpu.write_gp1(0x0400_0002).unwrap();
                let covered = submit(&mut gpu, &words[..prefix]);
                let extra = poly && shaded && prefix >= first + 2;
                assert_eq!(
                    covered,
                    if prefix < first {
                        0
                    } else if extra {
                        6
                    } else {
                        3
                    }
                );
                // The GPU has taken every word: both FIFO directions ask
                // for more even when the packet is incomplete.
                assert!(gpu.dma_ready(true));
                gpu.write_gp1(0x0400_0001).unwrap();
                assert!(gpu.dma_ready(true));
                gpu.write_gp1(reset).unwrap();
                assert_ne!(gpu.status() & COMMAND_READY, 0);
                let pixels = read(&mut gpu, 0, 0, 3, 3);
                assert_eq!(pixels[0], if prefix >= first { 31 } else { 0 });
                assert_eq!(pixels[8], if extra { 31 } else { 0 });
            }
        }
    }
}

#[test]
fn oversized_segments_advance_the_strip_and_clipped_pixels_preserve_shading_phase() {
    let mut gpu = line_gpu();
    // Advance from -1024 to 0 without drawing, then draw 0..4. The rejected
    // segment must still install its endpoint and color for the next segment.
    assert_eq!(
        submit(
            &mut gpu,
            &[0x5800_00ff, 0x400, 0xff00, 0, 0xff0000, 4, 0x5555_5555]
        ),
        5
    );
    assert_eq!(
        read(&mut gpu, 0, 0, 5, 1),
        [0x03e0, 0x22e0, 0x4200, 0x5d00, 0x7c00]
    );
    // The measured -208 + -1024 wraps to 816. Mirror row 512 only after clipping.
    no_work(
        &mut gpu,
        &[
            0xe300_0000 | area(818, 512),
            0xe400_0000 | area(820, 512),
            0xe500_0400,
            0xe600_0003,
        ],
    );
    upload_row(&mut gpu, 819, 0, &[0x8765]);
    assert_eq!(
        submit(
            &mut gpu,
            &[0x5000_0000, xy(0xff30, 512), 0xff, xy(0xff34, 512)]
        ),
        3
    );
    assert_eq!(read(&mut gpu, 817, 0, 5, 1), [0, 0x8010, 0x8765, 0x801f, 0]);
}

#[test]
fn span_limits_apply_before_clipping_and_degenerate_gouraud_uses_first_color() {
    let mut gpu = line_gpu();
    for (a, b, valid) in [
        (xy(0, 0), xy(1023, 0), true),
        (xy(0xffff, 0), xy(1023, 0), false),
        (xy(0, 0), xy(0, 511), true),
        (xy(0, 0xffff), xy(0, 511), false),
    ] {
        for (start, end) in [(a, b), (b, a)] {
            fill(&mut gpu, 0, 0, xy(16, 1));
            no_work(&mut gpu, &[0xe400_0000]);
            assert_eq!(
                submit(&mut gpu, &[0x4000_00ff, start, end]),
                u32::from(valid)
            );
            assert_eq!(read(&mut gpu, 0, 0, 1, 1), [if valid { 31 } else { 0 }]);
        }
    }
    assert_eq!(submit(&mut gpu, &[0x5000_ff00, 0, 0xff, 0]), 1);
    assert_eq!(read(&mut gpu, 0, 0, 1, 1), [0x03e0]);
}

#[test]
fn long_polyline_keeps_drawing_until_a_continuation_terminator() {
    let mut gpu = line_gpu();
    no_work(&mut gpu, &[0x4800_00ff, xy(0, 0)]);
    for x in 1..=600 {
        assert_eq!(gpu.write_now(xy(x, x & 1)), Ok(2));
    }
    no_work(&mut gpu, &[0x5fff_5fff]);
    let pixels = read(&mut gpu, 0, 0, 602, 2);
    for x in 0..602 {
        for y in 0..2 {
            assert_eq!(
                pixels[y * 602 + x],
                if x <= 600 && y == x & 1 { 31 } else { 0 }
            );
        }
    }
}

#[cfg(not(debug_assertions))]
#[test]
#[ignore = "host GP0 line submission and rasterization benchmark"]
fn desktop_line_microbenchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    const DRAWS: u32 = 8192;
    let mut gpu = line_gpu();
    for (name, packet, mode) in [
        ("flat", &[0x4000_00f8, 0, xy(255, 85)][..], 0),
        (
            "Gouraud dithered",
            &[0x5000_0000, 0, 0xff, xy(255, 85)][..],
            0x200,
        ),
    ] {
        no_work(&mut gpu, &[0xe100_0000 | mode]);
        for _ in 0..8 {
            assert_eq!(submit(&mut gpu, packet), 256);
        }
        let start = Instant::now();
        let mut covered = 0;
        for _ in 0..DRAWS {
            covered += submit(black_box(&mut gpu), black_box(packet));
        }
        let elapsed = start.elapsed();
        assert_eq!(covered, DRAWS * 256);
        assert_eq!(read(&mut gpu, 255, 85, 1, 1), [31]);
        println!(
            "{name}: {:.2} host ns/256-pixel line ({DRAWS} draws)",
            elapsed.as_secs_f64() * 1e9 / f64::from(DRAWS)
        );
    }
}

#[test]
fn flat_horizontal_clips_signed_wrap_but_charges_the_full_row() {
    for (offset, start, end) in [(0, 990, 1000), (30, 1010, 1023), (44, 1, 0)] {
        let mut gpu = line_gpu();
        no_work(
            &mut gpu,
            &[0xe300_0000 | area(990, 0), 0xe500_0000 | offset],
        );
        // Guest X runs from 980 to 1000. After an 11-bit wrap it is negative.
        for word in [0x4000_00ff, xy(1000, 2), xy(980, 2)] {
            gpu.write_gp0(word).unwrap();
        }
        let time = cost::line_pixel(true, false) + 20 * cost::line_pixel(false, false);
        assert_eq!(gpu.finish(), cost::Meter::ticks(time));
        for x in 0..1024 {
            assert_eq!(
                pixel(&gpu, x, 2),
                if (start..=end).contains(&x) { 31 } else { 0 }
            );
        }
    }
}
