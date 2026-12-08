use super::*;

fn copy(gpu: &mut Gpu, source: u32, destination: u32, size: u32) -> u32 {
    submit(gpu, &[0x8000_0000, source, destination, size])
}

fn ramp(len: u16) -> Vec<u16> {
    (0..len).map(|x| 0x4000 + x).collect()
}

// SCPH-5501 14CPY, after ps1-tests gpu/vram-to-vram-overlap: an s×s block
// (pixel 4000h+64y+2x) at (4+ox, 4+oy) in a zeroed (s+8)² cell is copied by
// dx -3..3, for dy -1, 0 and 1. Each value is the CRC of the whole cell.
// https://psx.wiki/tests/gpu-rasterization/
const OVERLAP: [(u32, u32, u32, [u32; 21]); 7] = [
    (
        2,
        0,
        0,
        [
            0x8afe5c49, 0x3ea6b737, 0x181af0f7, 0x6a2e407a, 0xaef0bd4f, 0x7c9d14a9, 0x30a5b25c,
            0xb11ff251, 0xd5e868eb, 0x50f985b4, 0x9452635d, 0xa3e148c8, 0x702b79f2, 0x46c6795c,
            0xe082917b, 0xdf113383, 0x19aabfce, 0x9bf578ad, 0xbc151cc8, 0x9db43342, 0x8d17532d,
        ],
    ),
    (
        8,
        0,
        0,
        [
            0x2b035764, 0x592eb9b8, 0x77a20015, 0x3a462060, 0x52174c07, 0x562278c2, 0x2e80011f,
            0x76bdfc2a, 0xed9de864, 0x4011acc9, 0xb87d6b14, 0x910b29f1, 0x41296584, 0x38bc626f,
            0x54587e02, 0xc32831b5, 0xc85880d9, 0x77b525eb, 0x415ee80a, 0xdf8c182d, 0xc8bfb7a1,
        ],
    ),
    (
        15,
        0,
        0,
        [
            0x6c1f1758, 0x805b376b, 0x10b8f0e5, 0xf7b3cc28, 0x57446d25, 0x892c44df, 0x4b7d7fb6,
            0x7c68d67b, 0xf20a24d9, 0xb604f2e4, 0xd01ea284, 0x05c5d018, 0xb51be940, 0xad1a9642,
            0x6ed0e8e6, 0xddcbe10b, 0x2799e886, 0x185dd36c, 0xa1180b78, 0x7e94d206, 0x66ac4e47,
        ],
    ),
    (
        16,
        0,
        0,
        [
            0xa5041f63, 0x28da841b, 0xfe9bd7df, 0xda218062, 0x10df2327, 0xf51dc80c, 0xbe8560a4,
            0xecd61e2d, 0x2962169a, 0x60728c2f, 0xe3a58ebf, 0x42aaa2d1, 0x3424d83b, 0x5b77cf84,
            0x1c2ed0f7, 0xce0c2f69, 0x19135606, 0x78c940e6, 0xfc128dbb, 0x5fcd1ea3, 0x7d2c911c,
        ],
    ),
    (
        16,
        1,
        0,
        [
            0x139f1927, 0x53b1ee87, 0x7144c68c, 0x5ed70784, 0x3b3585e8, 0xd9ad0b76, 0xac4487b2,
            0x5edbfc92, 0xb65a769a, 0xb71a3493, 0xeb6b3615, 0xefe552f8, 0xbc7d244b, 0xbf28e0c3,
            0x61123106, 0x740d903a, 0x68652163, 0x8abfdb58, 0xb6e50e00, 0x23e5b51d, 0xd9e81195,
        ],
    ),
    (
        16,
        0,
        1,
        [
            0x5d23c87b, 0x3a38f41e, 0x8a72b86b, 0xa0086299, 0x716c9217, 0xaa5659bb, 0xfeecfea7,
            0xb050533d, 0xc31a9be3, 0x9119527e, 0x86b35055, 0x31dd76a3, 0x3c868e4e, 0xeffd64ad,
            0xaf5f0309, 0x46438eba, 0xdb4067ff, 0x2734dbf4, 0x49b43c37, 0x5c369b7d, 0x2197c302,
        ],
    ),
    (
        16,
        1,
        1,
        [
            0xb5b2b10a, 0xcfc29830, 0xa42654b1, 0x8f6de6ec, 0x78fd8140, 0xc4916694, 0x5f0c508d,
            0xcc67bdba, 0x1b92b4f0, 0x5b68f3a0, 0x501009b0, 0xfc298cd7, 0x6db0f07d, 0x1420d117,
            0x7f7c8a98, 0x3df737d4, 0x187a4370, 0xfb0b8b85, 0x14192340, 0xf6566f7d, 0x8ccf87d8,
        ],
    ),
];

#[test]
fn overlapping_blocks_match_every_14cpy_cell() {
    let mut gpu = Gpu::new().unwrap();
    for (size, ox, oy, crcs) in OVERLAP {
        let (bx, by) = (68 + ox, 68 + oy);
        let mut crc = crcs.into_iter();
        for dy in [-1, 0, 1] {
            for dx in -3..=3 {
                assert_eq!(fill(&mut gpu, 0, xy(64, 64), xy(32, 32)), 32 * 32);
                for y in 0..size {
                    let row: Vec<u16> = (0..size)
                        .map(|x| (0x4000 + 64 * y + 2 * x) as u16)
                        .collect();
                    upload_row(&mut gpu, bx, by + y, &row);
                }
                let to = xy(bx.wrapping_add_signed(dx), by.wrapping_add_signed(dy));
                assert_eq!(copy(&mut gpu, xy(bx, by), to, xy(size, size)), size * size);
                let cell = read(&mut gpu, 64, 64, size + 8, size + 8);
                assert_eq!(
                    crc32(&cell),
                    crc.next().unwrap(),
                    "{size}x{size} at +({ox},{oy}) moved ({dx},{dy})"
                );
            }
        }
    }
}

// 14CPY: a row of pixel 4000h+x moved one pixel each way, against a copy
// through an unbounded buffer. Only rightward moves past 128 pixels differ.
#[test]
fn rows_move_through_a_128_pixel_buffer() {
    let mut gpu = Gpu::new().unwrap();
    for (width, differ) in [(100, 0), (127, 0), (128, 0), (129, 1), (200, 1), (300, 2)] {
        for right in [true, false] {
            let row = ramp(width as u16 + 1);
            upload_row(&mut gpu, 0, 8, &row);
            let (from, to) = if right { (0, 1) } else { (1, 0) };
            assert_eq!(copy(&mut gpu, xy(from, 8), xy(to, 8), xy(width, 1)), width);
            let mut buffered = row.clone();
            buffered.copy_within(from as usize..(from + width) as usize, to as usize);
            let actual = read(&mut gpu, 0, 8, width + 1, 1);
            let wrong: Vec<usize> = (0..actual.len())
                .filter(|&i| actual[i] != buffered[i])
                .collect();
            if !right {
                assert!(wrong.is_empty(), "width {width} moved left: {wrong:?}");
                continue;
            }
            assert_eq!(wrong.len(), differ, "width {width} moved right");
            if differ != 0 {
                assert_eq!((wrong[0], actual[129]), (129, 0x407f));
            }
        }
    }
}

// 14CPY: width 0 and 400h copy 1024 pixels, 401h copies one. Heights keep
// nine bits the same way.
#[test]
fn zero_and_overflowing_sizes_select_the_documented_extents() {
    let mut gpu = Gpu::new().unwrap();
    upload_row(&mut gpu, 0, 10, &ramp(1024));
    for (width, copied) in [(0, 1024), (0x400, 1024), (0x401, 1), (0xffff, 1023)] {
        assert_eq!(fill(&mut gpu, 0, xy(0, 11), xy(0x3f1, 1)), 1024);
        assert_eq!(copy(&mut gpu, xy(0, 10), xy(0, 11), xy(width, 1)), copied);
        let row = read(&mut gpu, 0, 11, 1024, 1);
        for (x, &pixel) in row.iter().enumerate() {
            let expected = if x < copied as usize {
                0x4000 + x as u16
            } else {
                0
            };
            assert_eq!(pixel, expected, "width {width:#x}, x {x}");
        }
    }
    for (height, rows) in [(0, 512), (0x200, 512), (0x201, 1)] {
        let mut gpu = Gpu::new().unwrap();
        image(&mut gpu, 0xa000_0000, 0, xy(1, 0));
        for y in (0..512).step_by(2) {
            assert_eq!(gpu.write_now((0x4000 + y) | ((0x4001 + y) << 16)), Ok(0));
        }
        assert_eq!(copy(&mut gpu, 0, xy(1, 0), xy(1, height)), rows);
        let columns = read(&mut gpu, 0, 0, 2, 512);
        for y in 0..512 {
            let expected = if y < rows { 0x4000 + y as u16 } else { 0 };
            assert_eq!(
                columns[2 * y as usize + 1],
                expected,
                "height {height:#x}, y {y}"
            );
        }
    }
}

// 14CPY wrap and mask cases, with the capture's GPUREAD values and CRCs.
#[test]
fn coordinates_wrap_and_both_mask_settings_match_14cpy() {
    let mut gpu = Gpu::new().unwrap();
    upload_row(&mut gpu, 0, 20, &ramp(1024));
    // The source wraps from X 1023 to 0.
    copy(&mut gpu, xy(1016, 20), xy(100, 21), xy(16, 1));
    let wrapped = read(&mut gpu, 100, 21, 16, 1);
    assert_eq!(
        wrapped,
        (0x43f8..0x4400).chain(0x4000..0x4008).collect::<Vec<u16>>()
    );
    assert_eq!(crc32(&wrapped), 0x588d_96ae);
    // So does the destination.
    copy(&mut gpu, xy(0, 20), xy(1016, 22), xy(16, 1));
    let tail = read(&mut gpu, 0, 22, 8, 1);
    assert_eq!(tail, (0x4008..0x4010).collect::<Vec<u16>>());
    assert_eq!(crc32(&tail), 0xca4d_44ff);
    // Coordinates keep 10 and 9 bits: source X 404h is 4, destination Y 916 is 404.
    copy(&mut gpu, xy(0x404, 20), xy(0, 404 + 512), xy(4, 1));
    let masked = read(&mut gpu, 0, 404, 4, 1);
    assert_eq!(masked, [0x4004, 0x4005, 0x4006, 0x4007]);
    assert_eq!(crc32(&masked), 0xc131_685b);
    // E6 bit 0 sets bit 15 on every copied pixel.
    no_work(&mut gpu, &[0xe600_0001]);
    copy(&mut gpu, xy(0, 20), xy(0, 30), xy(4, 1));
    let marked = read(&mut gpu, 0, 30, 4, 1);
    assert_eq!(marked, [0xc000, 0xc001, 0xc002, 0xc003]);
    assert_eq!(crc32(&marked), 0x0099_b424);
    // E6 bit 1 keeps a destination pixel that has bit 15 set.
    no_work(&mut gpu, &[0xe600_0000]);
    upload_row(&mut gpu, 0, 31, &[0, 0x8000, 0, 0]);
    no_work(&mut gpu, &[0xe600_0002]);
    copy(&mut gpu, xy(0, 20), xy(0, 31), xy(4, 1));
    let kept = read(&mut gpu, 0, 31, 4, 1);
    assert_eq!(kept, [0x4000, 0x8000, 0x4002, 0x4003]);
    assert_eq!(crc32(&kept), 0x17ad_4d9a);
    // A copy onto itself changes nothing.
    no_work(&mut gpu, &[0xe600_0000]);
    upload_row(&mut gpu, 0, 32, &[0x1111; 4]);
    copy(&mut gpu, xy(0, 32), xy(0, 32), xy(4, 1));
    let same = read(&mut gpu, 0, 32, 4, 1);
    assert_eq!(same, [0x1111; 4]);
    assert_eq!(crc32(&same), 0x4db8_ecf5);
}

#[test]
fn partial_copies_are_cut_by_a_reset_and_completed_ones_ignore_the_drawing_area() {
    for opcode in [0x80, 0x9f] {
        let words = [(opcode << 24) | 0x00ff_ffff, xy(0, 40), xy(8, 41), xy(4, 1)];
        for prefix in 1..words.len() {
            let mut gpu = Gpu::new().unwrap();
            upload_row(&mut gpu, 0, 40, &[1, 2, 3, 4]);
            gpu.write_gp1(0x0400_0002).unwrap();
            no_work(&mut gpu, &words[..prefix]);
            // The GPU has taken the words, so direction 2 asks for more.
            assert!(gpu.dma_ready(true), "{prefix} words");
            assert_eq!(gpu.status() & COMMAND_READY, 0);
            gpu.write_gp1(0x0100_0000).unwrap();
            assert_ne!(gpu.status() & COMMAND_READY, 0);
            assert_eq!(read(&mut gpu, 8, 41, 4, 1), [0; 4]);
        }
        // The reset drawing area is the single pixel at (0,0); a copy is
        // neither clipped by it nor moved by the drawing offset.
        let mut gpu = Gpu::new().unwrap();
        upload_row(&mut gpu, 0, 40, &[1, 2, 3, 4]);
        no_work(&mut gpu, &[0xe500_0000 | (5 << 11) | 5]);
        assert_eq!(submit(&mut gpu, &words), 4);
        assert_eq!(read(&mut gpu, 8, 41, 4, 1), [1, 2, 3, 4]);
    }
}

// Unqualified by any capture: a copy invalidates cached texels when its size
// word arrives, as an image-transfer header does.
#[test]
fn completed_copies_discard_cached_texels() {
    let words = [0x8000_0000, xy(900, 300), xy(904, 300), xy(1, 1)];
    for prefix in 1..=words.len() {
        let mut gpu = stale_page();
        let work: u32 = words[..prefix]
            .iter()
            .map(|&w| gpu.write_now(w).unwrap())
            .sum();
        assert_eq!(work, u32::from(prefix == words.len()));
        gpu.write_gp1(0x0100_0000).unwrap();
        let expected = if prefix == words.len() {
            0x03e0
        } else {
            0x001f
        };
        assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), expected);
    }
}

#[cfg(not(debug_assertions))]
#[test]
#[ignore = "host VRAM-to-VRAM copy microbenchmark"]
fn desktop_copy_microbenchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    const COPIES: u32 = 1024;
    const AREA: u32 = 256 * 64;
    for (name, to) in [
        ("separate", xy(512, 256)),
        ("one pixel right", xy(1, 0)),
        ("one row down", xy(0, 1)),
    ] {
        let mut gpu = Gpu::new().unwrap();
        for y in 0..65 {
            upload_row(&mut gpu, 0, y, &ramp(257));
        }
        let words = [0x8000_0000, 0, to, xy(256, 64)];
        for _ in 0..8 {
            assert_eq!(submit(&mut gpu, &words), AREA);
        }
        let start = Instant::now();
        let mut copied = 0;
        for _ in 0..COPIES {
            copied += submit(black_box(&mut gpu), black_box(&words));
        }
        let elapsed = start.elapsed();
        assert_eq!(copied, COPIES * AREA);
        if name == "separate" {
            assert_eq!(read(&mut gpu, 512, 256, 256, 1), ramp(256));
        }
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(COPIES);
        println!(
            "256x64 copy, {name}: {ns:.0} host ns/copy, {:.2} ns/pixel ({COPIES} copies)",
            ns / f64::from(AREA)
        );
    }
}
