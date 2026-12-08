use super::*;
use crate::devices::gpu::VRAM_HEIGHT;

impl Drawing {
    fn triangle(
        &self,
        vram: &mut [u16],
        vertices: [Vertex; 3],
        style: Style,
        meter: &mut Meter,
    ) -> u32 {
        let mut render = super::super::Submission::new();
        render
            .batch
            .begin(gpu_hal::raster::DRAW, style.mode, style.mask);
        self.draw(&mut render, vram, vertices, style, meter)
    }
}

fn vertex(x: i32, y: i32, color: u32) -> Vertex {
    Vertex::new((x as u32 & 0x7ff) | ((y as u32 & 0x7ff) << 16), color)
}

fn opaque(opcode: u8, dither: bool, mask: u32) -> Style {
    Style::new(PolygonOp(opcode), u32::from(dither) << 9, mask)
}

fn area(x0: u32, y0: u32, x1: u32, y1: u32, dx: i32, dy: i32) -> Drawing {
    Drawing {
        top_left: x0 | (y0 << 10),
        bottom_right: x1 | (y1 << 10),
        offset: (dx as u32 & 0x7ff) | ((dy as u32 & 0x7ff) << 11),
        skip: None,
    }
}

fn crc_box(ram: &[u16], x: usize, y: usize, width: usize, height: usize) -> u32 {
    let mut crc = u32::MAX;
    for row in &ram.as_chunks::<VRAM_WIDTH>().0[y..y + height] {
        for p in &row[x..x + width] {
            for byte in p.to_le_bytes() {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
                }
            }
        }
    }
    !crc
}

#[test]
fn hardware_pgt_boxes_match_with_and_without_dither() {
    let drawing = area(0, 0, 1023, 511, 0, 0);
    let mut ram = vec![0u16; VRAM_WIDTH * VRAM_HEIGHT];
    for (points, radius, count, hashes) in [
        (
            [(130, 384), (131, 377), (124, 380)],
            4,
            24,
            [0x84d7_c27a, 0xfcf8_2fbe],
        ),
        (
            [(141, 380), (122, 391), (122, 369)],
            13,
            219,
            [0xcfdc_0967, 0x3fba_20e2],
        ),
        (
            [(137, 389), (116, 384), (132, 368)],
            13,
            216,
            [0x19f2_d47b, 0xc188_687a],
        ),
    ] {
        let mut tri =
            core::array::from_fn(|i| vertex(points[i].0, points[i].1, [0xff0000, 0xff00, 0xff][i]));
        for _ in 0..3 {
            for (dither, expected) in [false, true].into_iter().zip(hashes) {
                ram.fill(0);
                assert_eq!(
                    drawing.triangle(
                        &mut ram,
                        tri,
                        opaque(0x30, dither, 0),
                        &mut Meter::default()
                    ),
                    count
                );
                let side = 2 * radius + 5;
                let crc = crc_box(&ram, 128 - radius - 2, 380 - radius - 2, side, side);
                assert_eq!(crc, expected, "{points:?}, dither {dither}");
            }
            tri.rotate_left(1);
        }
    }
}

#[test]
fn gp0_flat_and_gouraud_triangles_and_quads_match_scph5501_pdt_readbacks() {
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    gpu.write_now(0xe407_ffff).unwrap();
    let xy = [
        20 | (280 << 16),
        44 | (280 << 16),
        20 | (304 << 16),
        44 | (304 << 16),
    ];
    let colors = [0x0b2b4b, 0x4b0b2b, 0x2b4b0b, 0x6b6b6b];
    for (opcode, count, hashes) in [
        (0x20, 3, [0xc0b7_cb0b, 0xc0b7_cb0b]),
        (0x28, 4, [0xda60_d575, 0xda60_d575]),
        (0x30, 3, [0x4a7c_af4c, 0x30cc_57a5]),
        (0x38, 4, [0x0b38_04f9, 0xbb33_b320]),
    ] {
        let shaded = opcode & 0x10 != 0;
        for (dither, hash) in [false, true].into_iter().zip(hashes) {
            gpu.vram.fill(0);
            gpu.write_now(0xe100_0000 | (u32::from(dither) << 9))
                .unwrap();
            gpu.write_now((opcode << 24) | if shaded { colors[0] } else { 0x6b4b2b })
                .unwrap();
            for i in 0..count {
                if shaded && i != 0 {
                    gpu.write_now(colors[i]).unwrap();
                }
                gpu.write_now(xy[i]).unwrap();
            }
            assert_eq!(
                crc_box(&gpu.vram, 20, 280, 32, 24),
                hash,
                "GP0 {opcode:02x}, dither {dither}"
            );
        }
    }
}

fn raw_polygon<const N: usize>(
    gpu: &mut crate::devices::gpu::Gpu,
    page: u16,
    points: [(i32, i32, u16); N],
) -> u32 {
    let command = match N {
        3 => 0x25a5_5a01,
        4 => 0x2da5_5a01,
        _ => unreachable!(),
    };
    assert_eq!(gpu.write_now(command), Ok(0));
    let mut covered = 0;
    for (i, (x, y, uv)) in points.into_iter().enumerate() {
        let xy = (y as u32) << 16 | u32::from(x as u16);
        assert_eq!(gpu.write_now(xy), Ok(0));
        let attr = if i == 1 { page } else { 0xffff };
        covered += gpu
            .write_now(u32::from(uv) | (u32::from(attr) << 16))
            .unwrap();
    }
    covered
}

#[test]
fn four_bit_palette_switch_recolors_stale_packed_words_without_evicting_them() {
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    gpu.write_now(0xe407_ffff).unwrap();
    gpu.vram.fill(0x4210);
    let packed = 256 * VRAM_WIDTH + 960;
    gpu.vram[packed..packed + 2].copy_from_slice(&[0xf210, 0x012f]);
    for (row, entries) in [
        (300, [0x001f, 0, 0x8000, 0xfc00]),
        (301, [0x4000, 0x8001, 0, 0x2345]),
    ] {
        for (index, color) in [0, 1, 2, 15].into_iter().zip(entries) {
            gpu.vram[row * VRAM_WIDTH + 1008 + index] = color;
        }
    }
    for (y, clut) in [(10, 0x4b3f), (11, 0x4b7f)] {
        let xy = |x: u32, y: u32| x | (y << 16);
        let packet = [
            0x2d00_0000,
            xy(32, y),
            clut << 16,
            xy(40, y),
            0x001f_0008,
            xy(32, y + 1),
            0,
            xy(40, y + 1),
            8,
        ];
        assert_eq!(
            packet
                .map(|w| gpu.write_now(w).unwrap())
                .into_iter()
                .sum::<u32>(),
            8
        );
        if y == 10 {
            // FILL overwrites both source halfwords, but leaves the texel line resident.
            for w in [0x0200_ff00, xy(960, 256), xy(16, 1)] {
                gpu.write_now(w).unwrap();
            }
            assert_eq!(gpu.vram[packed..packed + 2], [0x03e0; 2]);
        }
    }
    for w in [0xc000_0000, 0x000a_0020, 0x0002_0008] {
        gpu.write_now(w).unwrap();
    }
    for pair in [
        0x4210_001f,
        0xfc00_8000,
        0x8000_fc00,
        0x001f_4210,
        0x8001_4000,
        0x2345_4210,
        0x4210_2345,
        0x4000_8001,
    ] {
        assert_eq!(gpu.read_gp0(), Ok(pair));
    }
}

#[test]
fn scph5501_uvi_width_sweep_matches_all_224_published_row_signatures() {
    let rows = [
        "47031826E8EE7E45AEB89F5F2032D23840556D12E21729E31B90C9231A71106D",
        "CD483CAF6C3FDA00B865C0E542D6ADF600DC5DF01A4F2BBA0CA35A12A9750D4D",
        "CA3418634C7994FBBE0D6F5E94A8863CA00BF8995F4CF142ABC78ED29192CDDD",
        "087392BA328A41A72E7AA399268EE7A87D38623E0F420A1ED9242C11BE9242CF",
        "CEE13283439D6C9E1758A7F3FBFB5A01F19341998AE57C49AD63214B527C63F8",
        "4A376DB25EAFB573DB1DD4259A7F84CD1335D1C60C24599E548E217695AD99B8",
        "CBF5042B5D489DC6641CF6B32A2440FB5EDB25FC3D99CF862DE74326DC542E11",
        "835B41137206C6B15941E1B0ACBB6E3EE429BA93C631823B60F8B735097AB54D",
        "3FCB034739FBBC6DD1C1E44E7E47D56CD735101A5B890E8A6CB7ED7DD569E94C",
        "015709A964FBDAE27070D2C4F9106C7C1FA256E5D1734C631DF75116332127E0",
        "802CE7D5C904B34AFC5F577F0BEEFBBBEDA178FB8AE098FC7E04CD9254E205EA",
        "703245F245E7E629471E5C59939982DC02ACA53719698F38545E7355F56920AA",
        "363246EE6C9FCE137E8224301FA6A715622530B09BFE5AFB7E9905ED9C608E07",
        "7D2048DFC073BD4526CD386F241D6CA8177FD38B42C4E025A6B3FD3766D5296C",
    ];
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    gpu.write_now(0xe407_ffff).unwrap();
    let base = 256 * VRAM_WIDTH + 768;
    for (u, color) in gpu.vram[base..base + 256].iter_mut().enumerate() {
        *color = 0x4000 | u as u16;
    }
    for (i, row) in rows.into_iter().enumerate() {
        assert_eq!(row.len(), 64);
        for j in 0..16 {
            let w = (16 * i + j + 1) as i32;
            let hash = u16::from_str_radix(&row[4 * j..4 * j + 4], 16).unwrap();
            assert_eq!(
                raw_polygon(
                    &mut gpu,
                    0x11c,
                    [(0, 300, 0), (w, 300, 255), (0, 301, 0), (w, 301, 255)]
                ),
                w as u32
            );
            assert_eq!(
                crc_box(&gpu.vram, 0, 300, 256, 1) as u16,
                hash,
                "quad width {w}"
            );
        }
    }
}

#[test]
fn scph5501_tuv_quad_matches_u_steps_and_the_v_transition_at_the_internal_edge() {
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    gpu.write_now(0xe407_ffff).unwrap();
    gpu.vram.fill(0x5555);
    for v in 0..256 {
        for u in 0..256 {
            gpu.vram[(256 + v) * VRAM_WIDTH + 768 + u] = (v << 8 | u) as u16;
        }
    }
    assert_eq!(
        raw_polygon(
            &mut gpu,
            0x11c,
            [
                (20, 280, 0),
                (120, 280, 255),
                (20, 380, 0xff00),
                (120, 380, 0xffff)
            ]
        ),
        10000
    );
    let du = b"323232323233232323233232323232332323232332323232323323232323323232323233232323233232323232332323232";
    assert_eq!(du.len(), 99);
    for y in [0, 1, 50, 99] {
        let mut u = 0u16;
        for x in 0..100 {
            let v = match y {
                0 => 0,
                1 => 3,
                50 if x < 50 => 127,
                50 => 128,
                _ => 252,
            };
            let word = u | (v << 8);
            assert_eq!(
                gpu.vram[(280 + y) * VRAM_WIDTH + 20 + x],
                if word == 0 { 0x5555 } else { word },
                "({x},{y})"
            );
            if x < du.len() {
                u += u16::from(du[x] - b'0');
            }
        }
    }
}

#[test]
fn negative_and_skewed_uv_gradients_stay_anchored_through_clipping_and_page_wrap() {
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    let xy = [(-2, -2), (14, 2), (2, 14)];
    let colors = [200 | (155 << 8), 160 | (183 << 8), 220 | (207 << 8)];
    let vertices = xy.map(|(x, y)| vertex(x, y, 0));
    for v in 0..256 {
        for u in 0..256 {
            gpu.vram[(256 + v) * VRAM_WIDTH + ((960 + u) & 1023)] = (v << 8 | u) as u16;
        }
    }
    for word in [
        0xe300_0000 | (20 << 10) | 22,
        0xe400_0000 | (30 << 10) | 30,
        0xe500_0000 | (20 << 11) | 20,
        0xe100_0200,
    ] {
        gpu.write_now(word).unwrap();
    }
    for order in [[0, 1, 2], [1, 0, 2], [2, 1, 0]] {
        gpu.vram[..40 * VRAM_WIDTH].fill(0x1234);
        let count = raw_polygon(
            &mut gpu,
            0x11f,
            order.map(|i| (xy[i].0, xy[i].1, colors[i])),
        );
        let mut expected_count = 0;
        for y in 0..40i32 {
            for x in 0..40i32 {
                let hit = (22..=30).contains(&x)
                    && (20..=30).contains(&y)
                    && inside(vertices, x - 20, y - 20);
                let expected = if hit {
                    expected_count += 1;
                    let (dx, dy) = (x - 18, y - 18);
                    (200 - 3 * dx + 2 * dy) as u16 | (((155 + dx + 3 * dy) as u16) << 8)
                } else {
                    0x1234
                };
                assert_eq!(
                    gpu.vram[y as usize * VRAM_WIDTH + x as usize],
                    expected,
                    "({x},{y})"
                );
            }
        }
        assert_eq!(count, expected_count);
        assert!(count > 0);
    }
}

#[test]
fn mask_rejection_still_fetches_texels_but_clipped_primitives_do_not() {
    let mut gpu = crate::devices::gpu::Gpu::new().unwrap();
    gpu.vram[0] = 0x8000;
    gpu.vram[768] = 0x1555;
    gpu.write_now(0xe600_0002).unwrap();
    let dot = [(0, 0, 0), (1, 0, 0), (0, 1, 0)];
    assert_eq!(raw_polygon(&mut gpu, 0x10c, dot), 1);
    assert_eq!(gpu.vram[0], 0x8000);
    for word in [0x0200_ff00, 768, 0x0001_0010, 0xe600_0000] {
        gpu.write_now(word).unwrap();
    }
    assert_eq!(raw_polygon(&mut gpu, 0x10c, dot), 1);
    assert_eq!(gpu.vram[0], 0x1555);
    gpu.write_now(0x0100_0000).unwrap();
    assert_eq!(
        raw_polygon(&mut gpu, 0x10c, [(4, 0, 0), (5, 0, 0), (4, 1, 0)]),
        0
    );
    for word in [0x02ff_0000, 768, 0x0001_0010] {
        gpu.write_now(word).unwrap();
    }
    assert_eq!(raw_polygon(&mut gpu, 0x10c, dot), 1);
    assert_eq!(gpu.vram[0], 0x7c00);
}

fn inside(mut v: [Vertex; 3], x: i32, y: i32) -> bool {
    let cross =
        |a: Vertex, b: Vertex, x: i32, y: i32| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
    let orient = cross(v[0], v[1], v[2].x, v[2].y);
    if orient == 0 {
        return false;
    }
    if orient < 0 {
        v.swap(1, 2);
    }
    [(0, 1), (1, 2), (2, 0)].into_iter().all(|(i, j)| {
        let (a, b) = (v[i], v[j]);
        let edge = cross(a, b, x, y);
        edge > 0 || (edge == 0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
    })
}

#[test]
fn scanline_coverage_matches_a_half_plane_oracle_for_4096_ordered_triangles() {
    let points: [Vertex; 16] =
        core::array::from_fn(|i| vertex([-2, 0, 3, 7][i & 3], [-1, 1, 4, 8][i >> 2], 0xff));
    let drawing = area(1, 2, 6, 6, 1, -1);
    let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
    for a in points {
        for b in points {
            for c in points {
                let tri = [a, b, c];
                let work =
                    drawing.triangle(&mut ram, tri, opaque(0x20, false, 0), &mut Meter::default());
                let mut covered = 0;
                for y in 0..8 {
                    for x in 0..8 {
                        let hit = (1..=6).contains(&x)
                            && (2..=6).contains(&y)
                            && inside(tri, x - 1, y + 1);
                        covered += u32::from(hit);
                        assert_eq!(
                            core::mem::take(&mut ram[y as usize * VRAM_WIDTH + x as usize]),
                            if hit { 0x001f } else { 0 }
                        );
                    }
                }
                assert_eq!(work, covered);
            }
        }
    }
}

#[test]
fn size_limits_apply_before_scissoring_and_an_inverted_area_is_empty() {
    let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
    let drawing = area(0, 0, 15, 15, 0, 0);
    for (w, h, work) in [(1023, 511, 256), (1024, 511, 0), (1023, 512, 0)] {
        let tri = [
            vertex(-16, -16, 0xff),
            vertex(w - 16, -16, 0xff),
            vertex(-16, h - 16, 0xff),
        ];
        assert_eq!(
            drawing.triangle(&mut ram, tri, opaque(0x20, false, 0), &mut Meter::default()),
            work
        );
    }
    let tri = [vertex(0, 0, 0xff), vertex(16, 0, 0xff), vertex(0, 16, 0xff)];
    for (region, count) in [
        (area(4, 4, 5, 5, 0, 0), 4),
        (area(5, 4, 4, 5, 0, 0), 0),
        (area(4, 5, 5, 4, 0, 0), 0),
    ] {
        assert_eq!(
            region.triangle(&mut ram, tri, opaque(0x20, false, 0), &mut Meter::default()),
            count
        );
    }
}

#[test]
fn vertex_offset_wraps_without_rejecting_a_triangle_crossing_the_sign_boundary() {
    let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
    for (drawing, start, width, expected) in [
        (area(816, 300, 847, 315, -1024, 0), -208, 32, 272),
        (area(912, 300, 927, 315, 512, 0), 400, 120, 247),
    ] {
        ram.fill(0);
        let tri = [
            vertex(start, 300, 0xff),
            vertex(start + width, 300, 0xff),
            vertex(start, 316, 0xff),
        ];
        assert_eq!(
            drawing.triangle(&mut ram, tri, opaque(0x20, false, 0), &mut Meter::default()),
            expected
        );
        assert_eq!(ram.iter().filter(|&&p| p != 0).count(), expected as usize);
        assert_eq!(ram[300 * VRAM_WIDTH], 0);
    }
}

#[test]
fn clip_uses_ten_bit_logical_y_before_writing_nine_bit_physical_vram() {
    let drawing = area(256, 812, 271, 827, 0, 0);
    let mut ram = vec![0; VRAM_WIDTH * VRAM_HEIGHT];
    for (y, work) in [(300, 0), (812, 136)] {
        let tri = [
            vertex(256, y, 0xff),
            vertex(272, y, 0xff),
            vertex(256, y + 16, 0xff),
        ];
        assert_eq!(
            drawing.triangle(&mut ram, tri, opaque(0x20, false, 0), &mut Meter::default()),
            work
        );
    }
    assert_eq!(ram[300 * VRAM_WIDTH + 256], 0x1f);
    assert_eq!(ram[315 * VRAM_WIDTH + 256], 0x1f);
    assert_eq!(ram[315 * VRAM_WIDTH + 257], 0);
}

#[test]
fn dither_uses_destination_coordinates_and_mask_rejections_still_cost_work() {
    let mut ram = vec![0xdead; VRAM_WIDTH * VRAM_HEIGHT];
    let tri = [
        vertex(-4, -4, 0x070707),
        vertex(16, -4, 0x070707),
        vertex(-4, 16, 0x070707),
    ];
    let drawing = area(1, 2, 4, 5, 1, 1);
    let block = [[0, 0, 0, 1], [1, 0, 1, 0], [0, 1, 0, 0], [1, 0, 1, 0]];
    for y in 2..6 {
        for x in 1..5 {
            if (x, y) != (2, 3) {
                ram[y * VRAM_WIDTH + x] = 0;
            }
        }
    }
    assert_eq!(
        drawing.triangle(&mut ram, tri, opaque(0x30, true, 3), &mut Meter::default()),
        16
    );
    for y in 2..6 {
        for x in 1..5 {
            let expected = if (x, y) == (2, 3) {
                0xdead
            } else {
                0x8000 | (block[y & 3][x & 3] * 0x421)
            };
            assert_eq!(ram[y * VRAM_WIDTH + x], expected);
        }
    }
    assert_eq!(
        drawing.triangle(&mut ram, tri, opaque(0x20, true, 0), &mut Meter::default()),
        16
    );
    for y in 2..6 {
        assert_eq!(&ram[y * VRAM_WIDTH + 1..y * VRAM_WIDTH + 5], &[0; 4]);
    }
}
