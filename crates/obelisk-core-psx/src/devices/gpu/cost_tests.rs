//! The SCPH-5501 gputime figures (<https://psx.wiki/tests/gpu-command-timing/>)
//! against the cost model. Each figure is the median of four samples: system
//! clock cycles from the first GP0 store until a poll saw GPUSTAT bit 26.
//! gputime draws into rows 256 to 511 with a zero offset, and polls about
//! every 60 cycles, so a figure lies up to one poll after the drawing ends.
use super::*;

const AREA: [u32; 3] = [
    0xe300_0000 | (256 << 10),
    0xe400_0000 | (511 << 10) | 1023,
    0xe500_0000,
];
/// A 4-bit, 8-bit and 15-bit texture page at X 640, Y 0.
const PAGE4: u32 = 10;
const PAGE8: u32 = 10 | (1 << 7);
const PAGE15: u32 = 10 | (2 << 7);
/// Palettes at Y 240: X 0 and X 256.
const CLUT: u32 = 240 << 6;
const CLUT_OTHER: u32 = (240 << 6) | 16;

/// gputime's cold samples evict the cached texels but keep the palette: of
/// four cold 8-bit samples, only the first paid the 256-entry palette load
/// (835 then 582 cycles for 16x16). An image transfer header evicts only
/// texels; the capture does not record what gputime used.
const EVICT: [u32; 4] = [0xa000_0000, 500 << 16, 1 | (1 << 16), 0];

fn at(x: i32, y: i32) -> u32 {
    (x as u32 & 0xffff) | ((y as u32) << 16)
}

/// gputime's figure for a command: about 108 cycles of timer and first
/// poll, 12.5 per stored word, then the drawing time.
fn figure(gpu: &mut Gpu, words: &[u32]) -> u32 {
    for &word in words {
        gpu.write_gp0(word).unwrap();
    }
    108 + 25 * words.len() as u32 / 2 + gpu.finish()
}

struct Row {
    label: String,
    /// Words written, and allowed to finish, before the timed command.
    setup: Vec<u32>,
    words: Vec<u32>,
    cycles: u32,
}

fn row(label: impl Into<String>, setup: &[u32], words: Vec<u32>, cycles: u32) -> Row {
    Row {
        label: label.into(),
        setup: setup.to_vec(),
        words,
        cycles,
    }
}

fn fill(w: i32, h: i32) -> Vec<u32> {
    vec![0x0200_0000, at(0, 256), at(w, h)]
}

fn rect(op: u32, x: i32, y: i32, size: Option<(i32, i32)>) -> Vec<u32> {
    let mut words = vec![(op << 24) | 0x80_8080, at(x, y)];
    if op & 4 != 0 {
        words.push(CLUT << 16);
    }
    if let Some((w, h)) = size {
        words.push(at(w, h));
    }
    words
}

fn triangle(op: u32, points: &[(i32, i32)], uvs: &[(u32, u32)], page: u32) -> Vec<u32> {
    let mut words = vec![(op << 24) | 0x80_8080];
    for (i, &(x, y)) in points.iter().enumerate() {
        if i > 0 && op & 0x10 != 0 {
            words.push(0x40_6080);
        }
        words.push(at(x, y));
        if op & 4 != 0 {
            let (u, v) = uvs[i];
            let high = match i {
                0 => CLUT,
                1 => page,
                _ => 0,
            };
            words.push(u | (v << 8) | (high << 16));
        }
    }
    words
}

fn right(size: i32) -> [(i32, i32); 3] {
    [(0, 256), (size, 256), (0, 256 + size)]
}

fn square(size: i32) -> [(i32, i32); 4] {
    [(0, 256), (size, 256), (0, 256 + size), (size, 256 + size)]
}

fn texels(size: u32) -> [(u32, u32); 4] {
    [(0, 0), (size, 0), (0, size), (size, size)]
}

fn line(op: u32, from: (i32, i32), to: (i32, i32)) -> Vec<u32> {
    let mut words = vec![(op << 24) | 0x80_8080, at(from.0, from.1)];
    if op & 0x10 != 0 {
        words.push(0x40_6080);
    }
    words.push(at(to.0, to.1));
    words
}

fn copy(w: i32, h: i32) -> Vec<u32> {
    vec![0x8000_0000, at(0, 256), at(256, 384), at(w, h)]
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    // 02GFL
    for (w, h, cycles) in [
        (16, 1, 151),
        (16, 4, 152),
        (16, 16, 271),
        (16, 64, 516),
        (16, 256, 1665),
        (64, 16, 271),
        (128, 16, 331),
        (256, 16, 451),
        (512, 16, 698),
        (1009, 16, 1243),
        (32, 32, 332),
        (64, 64, 691),
        (128, 128, 1788),
        (256, 256, 5555),
        (512, 256, 9728),
        (1009, 256, 18035),
        (1009, 1, 271),
        (0, 100, 271),
        (64, 0, 153),
    ] {
        rows.push(row(format!("fill {w}x{h}"), &[], fill(w, h), cycles));
    }
    // 03GRC and 07GMK
    for (w, cycles) in [
        (1, 391),
        (4, 455),
        (8, 514),
        (15, 695),
        (16, 751),
        (17, 753),
        (31, 1243),
        (32, 1304),
        (64, 2335),
        (128, 4392),
        (256, 8457),
        (512, 16703),
        (1023, 33069),
    ] {
        rows.push(row(
            format!("rect {w}x64"),
            &[],
            rect(0x60, 0, 256, Some((w, 64))),
            cycles,
        ));
    }
    for (h, cycles) in [(1, 151), (2, 270), (8, 391), (32, 1241), (128, 4516)] {
        rows.push(row(
            format!("rect 64x{h}"),
            &[],
            rect(0x60, 0, 256, Some((64, h))),
            cycles,
        ));
    }
    for (w, h, x, y, cycles) in [
        (3, 200, 0, 256, 1060),
        (4, 200, 0, 256, 1121),
        (64, 64, 0, 224, 1243),
        (64, 64, 0, 160, 270),
        (64, 64, -32, 256, 1303),
        (64, 64, -64, 256, 270),
        (0, 64, 0, 256, 272),
    ] {
        let label = format!("rect {w}x{h} at {x},{y}");
        rows.push(row(label, &[], rect(0x60, x, y, Some((w, h))), cycles));
    }
    for (op, cycles) in [(0x68, 143), (0x70, 146), (0x78, 264)] {
        rows.push(row(
            format!("rect {op:02x}"),
            &[],
            rect(op, 0, 256, None),
            cycles,
        ));
    }
    for (w, cycles) in [
        (1, 575),
        (2, 661),
        (8, 854),
        (16, 1362),
        (17, 1303),
        (32, 2085),
        (64, 3548),
        (256, 12516),
    ] {
        rows.push(row(
            format!("semi rect {w}x64"),
            &[],
            rect(0x62, 0, 256, Some((w, 64))),
            cycles,
        ));
    }
    for (mask, cycles) in [(1, 2321), (2, 3538), (3, 3540)] {
        let setup = [0xe600_0000 | mask];
        rows.push(row(
            format!("rect 64x64 E6h={mask}"),
            &setup,
            rect(0x60, 0, 256, Some((64, 64))),
            cycles,
        ));
    }
    // 04GRT: warm repeats the draw; cold follows an eviction of the texels.
    for (page, depth, figures) in [
        (
            PAGE4,
            4,
            [
                (16, 400, 274),
                (32, 1310, 701),
                (64, 4850, 2338),
                (256, 18826, 18828),
            ],
        ),
        (
            PAGE8,
            8,
            [
                (16, 582, 278),
                (32, 1974, 700),
                (64, 7429, 7428),
                (256, 29135, 29135),
            ],
        ),
        (
            PAGE15,
            15,
            [
                (16, 881, 278),
                (32, 3128, 698),
                (64, 11918, 11915),
                (256, 46838, 46810),
            ],
        ),
    ] {
        for (w, cold, warm) in figures {
            let h = w.min(64);
            let words = rect(0x64, 0, 256, Some((w, h)));
            let mode = 0xe100_0000 | page;
            let mut setup = vec![mode];
            setup.extend(&words);
            setup.extend(EVICT);
            rows.push(row(
                format!("tex rect {depth}bpp {w}x{h} cold"),
                &setup,
                words.clone(),
                cold,
            ));
            let mut setup = vec![mode];
            setup.extend(&words);
            rows.push(row(
                format!("tex rect {depth}bpp {w}x{h} warm"),
                &setup,
                words,
                warm,
            ));
        }
    }
    for (page, depth, semi, raw) in [
        (PAGE4, 4, 6280, 4823),
        (PAGE8, 8, 9190, 7431),
        (PAGE15, 15, 13916, 11918),
    ] {
        for (op, kind, cycles) in [(0x66, "semi", semi), (0x65, "raw", raw)] {
            let words = rect(op, 0, 256, Some((64, 64)));
            let mut setup = vec![0xe100_0000 | page];
            setup.extend(&words);
            setup.extend(EVICT);
            rows.push(row(
                format!("{kind} tex rect {depth}bpp 64x64 cold"),
                &setup,
                words,
                cycles,
            ));
        }
    }
    for (page, depth, figures) in [
        (PAGE4, 4, [145, 264, 385]),
        (PAGE8, 8, [145, 265, 570]),
        (PAGE15, 15, [150, 324, 871]),
    ] {
        for (op, cycles) in [0x6c, 0x74, 0x7c].into_iter().zip(figures) {
            let words = rect(op, 0, 256, None);
            let mut setup = vec![0xe100_0000 | page];
            setup.extend(&words);
            setup.extend(EVICT);
            rows.push(row(
                format!("fixed {op:02x} {depth}bpp cold"),
                &setup,
                words,
                cycles,
            ));
        }
    }
    {
        let words = rect(0x64, 0, 256, Some((1, 1)));
        let mut other = words.clone();
        other[2] = CLUT_OTHER << 16;
        let mut setup = vec![0xe100_0000 | PAGE8];
        setup.extend(&other);
        rows.push(row("1x1 8bpp, CLUT changed", &setup, words.clone(), 381));
        let mut setup = vec![0xe100_0000 | PAGE8];
        setup.extend(&words);
        rows.push(row("1x1 8bpp, same CLUT", &setup, words, 149));
    }
    // 05GTR
    for (size, cycles) in [
        (1, 166),
        (4, 166),
        (8, 283),
        (16, 283),
        (32, 466),
        (64, 1310),
        (128, 4528),
        (256, 17136),
    ] {
        rows.push(row(
            format!("flat tri {size}"),
            &[],
            triangle(0x20, &right(size), &[], 0),
            cycles,
        ));
    }
    let tall = [(0, 256), (2, 256), (0, 456)];
    rows.push(row(
        "flat tri tall 2x200",
        &[],
        triangle(0x20, &tall, &[], 0),
        1073,
    ));
    let wide = [(0, 256), (200, 256), (0, 258)];
    rows.push(row(
        "flat tri wide 200x2",
        &[],
        triangle(0x20, &wide, &[], 0),
        343,
    ));
    for (size, cycles) in [(1, 302), (8, 374), (32, 929), (64, 2552), (128, 8859)] {
        rows.push(row(
            format!("gouraud tri {size}"),
            &[],
            triangle(0x30, &right(size), &[], 0),
            cycles,
        ));
    }
    for (size, cycles) in [(8, 284), (64, 2016), (128, 6830)] {
        rows.push(row(
            format!("semi flat tri {size}"),
            &[],
            triangle(0x22, &right(size), &[], 0),
            cycles,
        ));
    }
    rows.push(row(
        "semi gouraud tri 64",
        &[],
        triangle(0x32, &right(64), &[], 0),
        2556,
    ));
    for (size, cycles) in [(16, 360), (64, 2516), (128, 8984)] {
        rows.push(row(
            format!("flat quad {size}"),
            &[],
            triangle(0x28, &square(size), &[], 0),
            cycles,
        ));
    }
    rows.push(row(
        "gouraud quad 64",
        &[],
        triangle(0x38, &square(64), &[], 0),
        4742,
    ));
    rows.push(row(
        "semi flat quad 64",
        &[],
        triangle(0x2a, &square(64), &[], 0),
        3874,
    ));
    let shifted = |dx: i32, dy: i32| right(64).map(|(x, y)| (x + dx, y + dy));
    for (label, points, cycles) in [
        ("half above area", shifted(0, -32), 528),
        ("all above area", shifted(0, -64), 282),
        ("left of X 0", shifted(-64, 0), 284),
        (
            "1200 wide, not drawn",
            [(-600, 256), (600, 256), (-600, 320)],
            166,
        ),
    ] {
        rows.push(row(
            format!("flat tri 64, {label}"),
            &[],
            triangle(0x20, &points, &[], 0),
            cycles,
        ));
    }
    rows.push(row(
        "flat tri 64 E6h=2",
        &[0xe600_0002],
        triangle(0x20, &right(64), &[], 0),
        1977,
    ));
    // 06GTT
    for (page, depth, figures) in [
        (PAGE4, 4, [3851, 2512, 6995, 4721, 27264, 556, 450]),
        (PAGE8, 8, [4930, 3840, 9513, 9217, 36912, 621, 451]),
        (PAGE15, 15, [7170, 6237, 13958, 13964, 55025, 747, 447]),
    ] {
        let [
            tri_cold,
            tri_warm,
            quad_cold,
            quad_warm,
            big,
            small_cold,
            small_warm,
        ] = figures;
        for (label, points, uvs, cold, warm) in [
            (
                "tri 64",
                &right(64)[..],
                &texels(63)[..3],
                tri_cold,
                Some(tri_warm),
            ),
            (
                "quad 64",
                &square(64)[..],
                &texels(63)[..],
                quad_cold,
                Some(quad_warm),
            ),
            ("quad 128", &square(128)[..], &texels(127)[..], big, None),
            (
                "tri 16",
                &right(16)[..],
                &texels(15)[..3],
                small_cold,
                Some(small_warm),
            ),
        ] {
            let op = if points.len() == 4 { 0x2c } else { 0x24 };
            let words = triangle(op, points, uvs, page);
            let mut setup = words.clone();
            setup.extend(EVICT);
            rows.push(row(
                format!("tex {label} {depth}bpp cold"),
                &setup,
                words.clone(),
                cold,
            ));
            if let Some(warm) = warm {
                rows.push(row(
                    format!("tex {label} {depth}bpp warm"),
                    &words,
                    words.clone(),
                    warm,
                ));
            }
        }
    }
    for (label, op, size, page, tex, cycles) in [
        ("tex quad 64 tex 31", 0x2c, 64, PAGE15, 31, 7056),
        ("tex quad 64 tex 255", 0x2c, 64, PAGE15, 255, 38720),
        ("tex quad 256 tex 255", 0x2c, 256, PAGE15, 255, 217334),
        ("raw tex quad 15bpp 64", 0x2d, 64, PAGE15, 63, 13958),
        ("semi tex quad 15bpp 64", 0x2e, 64, PAGE15, 63, 15752),
        ("semi tex quad 4bpp 64", 0x2e, 64, PAGE4, 63, 7608),
        ("gouraud tex quad 15bpp 64", 0x3c, 64, PAGE15, 63, 14118),
        ("gouraud tex quad 4bpp 64", 0x3c, 64, PAGE4, 63, 7161),
        (
            "gouraud semi tex quad 15bpp 64",
            0x3e,
            64,
            PAGE15,
            63,
            15910,
        ),
    ] {
        let words = triangle(op, &square(size), &texels(tex), page);
        let mut setup = words.clone();
        setup.extend(EVICT);
        rows.push(row(label, &setup, words, cycles));
    }
    let words = triangle(0x24, &right(1), &[(0, 0); 3], PAGE15);
    let mut setup = words.clone();
    setup.extend(EVICT);
    rows.push(row("tex tri 1", &setup, words, 312));
    // 08GLN
    for (from, to, cycles) in [
        ((0, 300), (0, 300), 154),
        ((0, 300), (7, 300), 156),
        ((0, 300), (63, 300), 271),
        ((0, 300), (255, 300), 391),
        ((0, 300), (511, 300), 630),
        ((10, 256), (10, 263), 156),
        ((10, 256), (10, 319), 391),
        ((10, 256), (10, 455), 1057),
        ((0, 256), (63, 272), 271),
        ((0, 256), (63, 288), 330),
        ((0, 256), (63, 310), 396),
        ((0, 256), (63, 366), 634),
        ((0, 256), (63, 456), 1062),
        ((0, 256), (199, 455), 1060),
        ((10, 100), (10, 199), 156),
        ((10, 206), (10, 305), 331),
        ((-100, 300), (-1, 300), 272),
        ((-600, 300), (600, 300), 156),
    ] {
        let label = format!("line {from:?} to {to:?}");
        rows.push(row(label, &[], line(0x40, from, to), cycles));
    }
    for (op, from, to, cycles) in [
        (0x50, (0, 300), (63, 300), 278),
        (0x50, (0, 256), (63, 319), 469),
        (0x50, (10, 256), (10, 319), 476),
        (0x42, (0, 300), (63, 300), 271),
        (0x42, (10, 256), (10, 319), 575),
        (0x42, (0, 256), (63, 319), 635),
        (0x42, (0, 256), (63, 310), 574),
        (0x52, (0, 256), (63, 319), 712),
    ] {
        let label = format!("line {op:02x} {from:?} to {to:?}");
        rows.push(row(label, &[], line(op, from, to), cycles));
    }
    // 09GVV
    for (w, h, cycles) in [
        (1, 1, 165),
        (16, 1, 166),
        (256, 1, 466),
        (512, 1, 768),
        (1, 64, 1556),
        (8, 64, 1981),
        (15, 64, 2650),
        (16, 64, 2650),
        (17, 64, 2830),
        (32, 64, 3921),
        (16, 16, 768),
        (64, 64, 6045),
        (128, 128, 20955),
        (256, 64, 21086),
        (64, 128, 11984),
    ] {
        rows.push(row(format!("copy {w}x{h}"), &[], copy(w, h), cycles));
    }
    for (w, h, cycles) in [
        (8, 64, 2334),
        (16, 64, 3071),
        (17, 64, 3430),
        (32, 64, 4310),
        (64, 64, 7010),
        (128, 128, 24812),
    ] {
        rows.push(row(
            format!("copy {w}x{h} mask check"),
            &[0xe600_0002],
            copy(w, h),
            cycles,
        ));
    }
    rows
}

/// A figure lies up to one poll after the drawing ended.
const POLL: i64 = 60;

/// Model and figure agree within 5% or 70 cycles, plus one poll below.
#[test]
fn drawing_times_follow_the_gputime_figures() {
    let rows = rows();
    assert_eq!(rows.len(), 206);
    let mut failures = Vec::new();
    for row in rows {
        let mut gpu = Gpu::new().unwrap();
        gpu.vram.fill(0x5555);
        for &word in AREA.iter().chain(&row.setup) {
            gpu.write_now(word).unwrap();
        }
        let model = i64::from(figure(&mut gpu, &row.words));
        let cycles = i64::from(row.cycles);
        let allowed = (cycles * 5 / 100).max(70);
        if !(cycles - POLL - allowed..=cycles + allowed).contains(&model) {
            failures.push(format!("{}: console {cycles}, model {model}", row.label));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[cfg(feature = "gpu-timing")]
#[test]
fn native_coefficients_reproduce_guest_row_costs_before_rounding() {
    for polygon in [false, true] {
        for indexed in [false, true] {
            for reads in [false, true] {
                let rate =
                    super::cost::native_texture_rates(polygon, indexed, reads).map(u64::from);
                let pixels = super::cost::Pixels {
                    reads,
                    shaded: true,
                };
                for width in [0, 1, 4, 8, 10, 11, 16, 255, 1023] {
                    for skipped in 0..=width {
                        let drawn = width - skipped;
                        let write =
                            rate[0] + rate[1] * u64::from(drawn) + rate[2] * u64::from(skipped);
                        let shade = rate[4] + rate[5] * u64::from(width);
                        let reference = if polygon {
                            super::cost::polygon_row
                        } else {
                            super::cost::rect_row
                        };
                        assert_eq!(
                            write.max(shade).max(rate[3]),
                            reference(pixels, drawn, skipped)
                        );
                    }
                }
                let loads = super::cost::TextureLoads {
                    lines: 17,
                    clut_entries: 256,
                };
                assert_eq!(
                    17 * rate[6] + 256 * rate[7],
                    super::cost::texture(loads, indexed, polygon, reads)
                );
            }
        }
    }
}
