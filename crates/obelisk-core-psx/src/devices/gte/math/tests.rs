//! Architectural-register vectors. [12GDC] and [13GGP] are published
//! SCPH-5501 register readbacks. The small lighting scene, matrix sweep and
//! accumulator boundaries below are independent arithmetic cases.
//!
//! [12GDC]: https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gteres/12GDC.txt
//! [13GGP]: https://psx.wiki/tests/raw/20260928T0000Z-5501a-card-h/gteres/13GGP.txt

use super::Gte;
use cpu_r3000a::Cop2;

const SF: u32 = 1 << 19;
const LM: u32 = 1 << 10;
const FIFO: [u32; 3] = [0x1122_3344, 0x5566_7788, 0x99aa_bbcc];

fn data3(g: &Gte, base: u8) -> [u32; 3] {
    [base, base + 1, base + 2].map(|i| g.read_data(i))
}

fn set_data3(g: &mut Gte, base: u8, v: [u32; 3]) {
    for (i, n) in v.into_iter().enumerate() {
        g.write_data(base + i as u8, n);
    }
}

fn set_control3(g: &mut Gte, base: u8, v: [i32; 3]) {
    for (i, n) in v.into_iter().enumerate() {
        g.write_control(base + i as u8, n as u32);
    }
}

fn pair(a: i16, b: i16) -> u32 {
    u32::from(a as u16) | (u32::from(b as u16) << 16)
}

fn matrix(g: &mut Gte, base: u8, [[a, b, c], [d, e, f], [h, i, j]]: [[i16; 3]; 3]) {
    for (n, v) in [pair(a, b), pair(c, d), pair(e, f), pair(h, i), j as u32]
        .into_iter()
        .enumerate()
    {
        g.write_control(base + n as u8, v);
    }
}

fn vertex(g: &mut Gte, n: u8, [x, y, z]: [i16; 3]) {
    g.write_data(2 * n, pair(x, y));
    g.write_data(2 * n + 1, z as u32);
}

fn run(g: &mut Gte, word: u32) {
    // Nothing in these commands may advance SZ/SXY, clobber IR0 or MAC0,
    // change RGBC/any control operand, or push into the writable RES1.
    let unchanged = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 13, 14, 15, 16, 17, 18, 19, 23, 24, 30, 31,
    ];
    let before = unchanged.map(|i| g.read_data(i));
    let ctrl: [u32; 31] = core::array::from_fn(|i| g.read_control(i as u8));
    assert!(g.issue(word), "unhandled {word:07x}");
    assert_eq!(unchanged.map(|i| g.read_data(i)), before, "{word:07x}");
    assert_eq!(
        core::array::from_fn(|i| g.read_control(i as u8)),
        ctrl,
        "{word:07x}"
    );
}

fn check_mac_ir(g: &Gte, mac: [u32; 3], lm: bool) {
    assert_eq!(data3(g, 25), mac);
    let lo = if lm { 0 } else { -32768 };
    assert_eq!(data3(g, 9), mac.map(|n| (n as i32).clamp(lo, 32767) as u32));
}

#[test]
fn mvmva_selectors_use_signed_operands_and_snapshot_the_ir_vector() {
    const MATRICES: [[[i16; 3]; 3]; 4] = [
        [[2, -3, 5], [-7, 11, 13], [-17, 19, -23]],
        [[29, -31, -37], [41, 43, -47], [53, -59, 61]],
        [[-67, 71, 73], [79, -83, 89], [97, 101, -103]],
        [[-1440, 1440, -971], [5; 3], [11; 3]],
    ];
    let vectors: [[i16; 3]; 4] = [
        [25, 173, -137],
        [-251, 31, 78],
        [197, -211, 157],
        [-331, 307, -29],
    ];
    let tr = [41, -48, 2048];
    let bk = [-77, 84, -1024];
    let mut g = Gte::default();
    g.write_data(6, 0xa321_765a); // reserved matrix receives red*16 = 1440
    g.write_data(8, (-971i32) as u32);
    set_data3(&mut g, 20, FIFO);
    set_control3(&mut g, 5, tr);
    set_control3(&mut g, 13, bk);
    for i in 0..3 {
        matrix(&mut g, i as u8 * 8, MATRICES[i]);
        vertex(&mut g, i as u8, vectors[i]);
    }
    for (mx, m) in MATRICES.iter().enumerate() {
        for (v, vector) in vectors.into_iter().enumerate() {
            for (cv, bias) in [(0, tr), (1, bk), (3, [0; 3])] {
                for (sf, scale) in [(0, 1), (SF, 4096)] {
                    for lm in [0, LM] {
                        set_data3(&mut g, 9, vectors[3].map(|x| x as u32));
                        // Deliberately set the fake opcode and ignored bits too.
                        let word =
                            0x1f0_1bd2 | (mx as u32) << 17 | (v as u32) << 15 | cv << 13 | sf | lm;
                        run(&mut g, word);
                        let mac = core::array::from_fn(|i| {
                            let [a, b, c] = m[i].map(i32::from);
                            let [x, y, z] = vector.map(i32::from);
                            (bias[i] * 4096 + a * x + b * y + c * z).div_euclid(scale) as u32
                        });
                        check_mac_ir(&g, mac, lm != 0);
                        let mut flags = 0;
                        for (i, n) in mac.into_iter().enumerate() {
                            if !(if lm == 0 { -32768 } else { 0 }..=32767).contains(&(n as i32)) {
                                flags |= 1 << (24 - i);
                                if i != 2 {
                                    flags |= 1 << 31;
                                }
                            }
                        }
                        assert_eq!(g.read_control(31), flags, "{word:07x}");
                        assert_eq!(data3(&g, 20), FIFO);
                    }
                }
            }
        }
    }
}

#[test]
fn mvmva_far_color_discards_first_term_but_keeps_its_signed_flags() {
    let mut g = Gte::default();
    matrix(&mut g, 0, [[4096, 8192, 4096], [0, 0, -4096], [0, 4096, 0]]);
    // The first row overflows the positive MAC44 limit. The second row's
    // discarded -1 is legal even with lm=1; the third row's 32769 is not.
    set_control3(&mut g, 21, [i32::MAX, -1, 32769]);
    set_data3(&mut g, 9, [1, 2, (-3i32) as u32]);
    run(&mut g, SF | LM | (3 << 15) | (2 << 13) | 0x12);
    check_mac_ir(&g, [1, 3, 2], true);
    assert_eq!(g.read_control(31), 0xc140_0000);
}

#[test]
fn mvmva_wraps_each_partial_sum_and_narrows_to_mac32_before_ir() {
    let mut g = Gte::default();
    vertex(&mut g, 0, [1, 1, 1]);
    matrix(&mut g, 0, [[4096, -4096, 0], [-1, 1, 0], [0, 0, 0]]);
    set_control3(&mut g, 5, [i32::MAX, i32::MIN, 0]);
    // Each of the first two lanes crosses one MAC44 boundary, wraps,
    // then crosses the other boundary on the canceling term.
    run(&mut g, SF | 0x12);
    check_mac_ir(&g, [0x7fff_ffff, 0x8000_0000, 0], false);
    assert_eq!(g.read_control(31), 0xed80_0000);
    matrix(&mut g, 0, [[0; 3]; 3]);
    set_control3(&mut g, 5, [0x10_0000, 0x8_0000, -0x10_0000]);
    run(&mut g, 0x12);
    check_mac_ir(&g, [0, 0x8000_0000, 0], false);
    assert_eq!(g.read_control(31), 0x8080_0000);
}

#[test]
fn ggp_matches_console_op_sqr_gpf_gpl_in_all_shift_and_limit_modes() {
    // 13GGP, moderate set. In GPL sf=1, MAC3's old +7fffffff and
    // positive product overflow the 44-bit sum: MAC3 reads 80000919.
    for (op, sf, mac, rgb, flags) in [
        (
            0x0c,
            0,
            [0xff7e_6000, 0xfefc_c000, 0],
            None,
            [0x8180_0000; 2],
        ),
        (
            0x0c,
            SF,
            [0xffff_f7e6, 0xffff_efcc, 0],
            None,
            [0, 0x8180_0000],
        ),
        (
            0x28,
            0,
            [0x40_0000, 0x10_0000, 0x14b_5a90],
            None,
            [0x81c0_0000; 2],
        ),
        (0x28, SF, [0x400, 0x100, 0x14b5], None, [0; 2]),
        (
            0x3d,
            0,
            [0x40_0000, 0xffe0_0000, 0x91_a000],
            Some(0xabff_00ff),
            [0x81f8_0000; 2],
        ),
        (
            0x3d,
            SF,
            [0x400, 0xffff_fe00, 0x91a],
            Some(0xab91_0040),
            [0x10_0000, 0x8090_0000],
        ),
        (
            0x3e,
            0,
            [0x41_0000, 0xffdf_0000, 0x8091_9fff],
            Some(0xab00_00ff),
            [0x81f8_0000; 2],
        ),
        (
            0x3e,
            SF,
            [0x10400, 0xfffe_fe00, 0x8000_0919],
            Some(0xab00_00ff),
            [0x91f8_0000; 2],
        ),
    ] {
        for (lm, flag) in [0, LM].into_iter().zip(flags) {
            let mut g = Gte::default();
            g.write_data(6, 0xab00_0000);
            g.write_data(8, 0x800);
            set_data3(&mut g, 9, [0x800, 0xffff_fc00, 0x1234]);
            set_data3(&mut g, 20, FIFO);
            set_data3(&mut g, 25, [0x10000, 0xffff_0000, 0x7fff_ffff]);
            matrix(&mut g, 0, [[4096, 0, 0], [0, -2048, 0], [0, 0, 1024]]);
            run(&mut g, op | sf | lm);
            check_mac_ir(&g, mac, lm != 0);
            assert_eq!(data3(&g, 20), rgb.map_or(FIFO, |c| [FIFO[1], FIFO[2], c]));
            assert_eq!(g.read_control(31), flag, "op {op:x}, sf {sf:x}, lm {lm:x}");
        }
    }
}

#[test]
fn gdc_matches_console_depth_cue_and_each_of_three_fifo_results() {
    // 12GDC moderate set. sf=1 mixes 5/8 of the input with 3/8 far
    // color. sf=0 hits signed intermediate limits before the multiply.
    for (op, sf, mac, fifo, flag) in [
        (
            0x10,
            SF,
            [0x6c0, 0x680, 0x6a0],
            [FIFO[1], FIFO[2], 0x346a_686c],
            0,
        ),
        (
            0x10,
            0,
            [0x35f_fa00, 0xfd80_0000, 0xfda0_0000],
            [FIFO[1], FIFO[2], 0x3400_00ff],
            0x81f8_0000,
        ),
        (
            0x2a,
            SF,
            [0xaf8, 0x8ce, 0x704],
            [0x341b_375a, 0x3445_6285, 0x3470_8caf],
            0,
        ),
        (
            0x2a,
            0,
            [0xfdcc_0000, 0xfdbb_0000, 0xfdaa_0000],
            [0x3400_ffff, 0x3400_0000, 0x3400_0000],
            0x81f8_0000,
        ),
        (
            0x11,
            SF,
            [0x800, 0x400, 0x7e0],
            [FIFO[1], FIFO[2], 0x347e_4080],
            0,
        ),
        (
            0x11,
            0,
            [0x80_0000, 0x40_0000, 0xfdc0_0000],
            [FIFO[1], FIFO[2], 0x3400_ffff],
            0x81f8_0000,
        ),
        (
            0x29,
            SF,
            [0x4e0, 0x2c0, 0x510],
            [FIFO[1], FIFO[2], 0x3451_2c4e],
            0,
        ),
        (
            0x29,
            0,
            [0x32f_fa00, 0x31f_fa00, 0xfd78_0000],
            [FIFO[1], FIFO[2], 0x3400_ffff],
            0x81f8_0000,
        ),
    ] {
        for lm in [0, LM] {
            let mut g = Gte::default();
            g.write_data(6, 0x34a0_8060);
            g.write_data(8, 0x600);
            set_data3(&mut g, 9, [0x800, 0x400, 0xc00]);
            set_data3(&mut g, 20, FIFO);
            set_control3(&mut g, 21, [0x800, 0x400, 0x100]);
            run(&mut g, op | sf | lm);
            check_mac_ir(&g, mac, lm != 0);
            assert_eq!(data3(&g, 20), fifo, "op {op:x}, sf {sf:x}, lm {lm:x}");
            assert_eq!(g.read_control(31), flag);
        }
    }
}

fn lighting_scene() -> Gte {
    let mut g = Gte::default();
    g.write_data(6, 0xa9c0_8040);
    g.write_data(8, 2048);
    set_data3(&mut g, 9, [256, 512, 1024]); // for CC/CDP, bypass the light matrix
    set_data3(&mut g, 20, FIFO);
    set_control3(&mut g, 13, [64, 128, 192]);
    set_control3(&mut g, 21, [592, 96, 1216]);
    matrix(&mut g, 8, [[0, 4096, 0], [0, 0, 4096], [4096, 0, 0]]);
    matrix(
        &mut g,
        16,
        [[4096, 2048, 0], [0, 4096, -1024], [1024, 0, 4096]],
    );
    vertex(&mut g, 0, [512, 768, 1024]);
    vertex(&mut g, 1, [256, 512, 768]);
    vertex(&mut g, 2, [1024, 256, 512]);
    g
}

#[test]
fn lighting_color_and_depth_stages_produce_distinct_ordered_triples() {
    // L cycles (x,y,z) to (y,z,x). LCM + BK gives V0=(1344,1024,896),
    // V1=(960,832,576), V2=(576,384,1280). RGBC scales those by
    // (1/4,1/2,3/4); depth cue takes their midpoint with (592,96,1216).
    let nct = [0xa938_4054, 0xa924_343c, 0xa950_1824];
    let ncct = [0xa92a_2015, 0xa91b_1a0f, 0xa93c_0c09];
    let ncdt = [0xa93b_131d, 0xa933_101a, 0xa944_0917];
    let single = |c| [FIFO[1], FIFO[2], c];
    for (op, expected, mac) in [
        (0x1e, single(nct[0]), [1344, 1024, 896]),
        (0x20, nct, [576, 384, 1280]),
        (0x1b, single(ncct[0]), [336, 512, 672]),
        (0x3f, ncct, [144, 192, 960]),
        (0x13, single(ncdt[0]), [464, 304, 944]),
        (0x16, ncdt, [368, 144, 1088]),
        (0x1c, single(ncct[2]), [144, 192, 960]),
        (0x14, single(ncdt[2]), [368, 144, 1088]),
    ] {
        for lm in [0, LM] {
            let mut g = lighting_scene();
            run(&mut g, SF | lm | op);
            check_mac_ir(&g, mac, lm != 0);
            assert_eq!(data3(&g, 20), expected, "op {op:x}");
            assert_eq!(g.read_control(31), 0);
        }
    }
}

#[test]
fn lighting_without_fraction_shift_keeps_integer_products_at_every_stage() {
    // At sf=0 these are ordinary integer matrices. Together they scale
    // x,y,z by 2,2,3. Then RGBC scales by 32,64,128. With far color zero
    // and IR0=2, base + 2*(0-base) reverses the sign, even when lm=1.
    let code = 0x4c00_0000;
    let nc = [code, code | 0x1_0000, code | 0x1_0000];
    let ncc = [code | 0x60_1808, code | 0x90_2810, code | 0xc0_3818];
    let single = |c| [FIFO[1], FIFO[2], c];
    for (op, mac, fifo) in [
        (0x1e, [4, 6, 12], single(nc[0])),
        (0x20, [12, 14, 24], nc),
        (0x1b, [128, 384, 1536], single(ncc[0])),
        (0x3f, [384, 896, 3072], ncc),
        (0x13, [-128, -384, -1536], single(code)),
        (0x16, [-384, -896, -3072], [code; 3]),
        (0x1c, [384, 896, 3072], single(ncc[2])),
        (0x14, [-384, -896, -3072], single(code)),
    ] {
        for lm in [0, LM] {
            let mut g = Gte::default();
            matrix(&mut g, 8, [[2, 0, 0], [0, 1, 0], [0, 0, 3]]);
            matrix(&mut g, 16, [[1, 0, 0], [0, 2, 0], [0, 0, 1]]);
            vertex(&mut g, 0, [2, 3, 4]);
            vertex(&mut g, 1, [4, 5, 6]);
            vertex(&mut g, 2, [6, 7, 8]);
            g.write_data(6, code | 0x08_0402);
            g.write_data(8, 2);
            set_data3(&mut g, 9, [12, 7, 24]);
            set_data3(&mut g, 20, FIFO);
            run(&mut g, lm | op);
            check_mac_ir(&g, mac.map(|x| x as u32), lm != 0);
            assert_eq!(data3(&g, 20), fifo, "op {op:x}, lm {lm:x}");
            let flags = match (mac[0] < 0, lm) {
                (false, _) => 0,
                (true, 0) => 0x0038_0000,
                (true, _) => 0x81f8_0000,
            };
            assert_eq!(g.read_control(31), flags);
        }
    }
}

#[test]
fn lighting_clamps_each_matrix_stage_and_retains_first_vertex_flags() {
    let mut g = Gte::default();
    matrix(&mut g, 8, [[8192, 0, 0], [0, -4096, 0], [0, 0, 4096]]);
    matrix(&mut g, 16, [[-16, 0, 0], [0, -4096, 0], [0, 0, 4096]]);
    set_control3(&mut g, 13, [256, 128, 32]);
    vertex(&mut g, 0, [32767, 80, 16]);
    vertex(&mut g, 1, [0, 0, 0]);
    vertex(&mut g, 2, [32, -16, 16]);
    // First light result clamps X to 32767; the color matrix gives 128,
    // not zero. With lm=1, only the first light stage clamps -80 to 0.
    for (lm, first, flags) in [
        (0, 0x0003_0d08, 0x8100_0000),
        (LM, 0x0003_0808, 0x8180_0000),
    ] {
        run(&mut g, SF | lm | 0x20);
        assert_eq!(data3(&g, 20), [first, 0x0002_0810, 0x0003_070f]);
        check_mac_ir(&g, [255, 112, 48], lm != 0);
        assert_eq!(g.read_control(31), flags);
    }
    run(&mut g, SF | 0x28);
    assert_eq!(g.read_control(31), 0); // next command, not next vertex, clears FLAG
}

#[test]
fn depth_delta_wraps_at_44_bits_and_is_signed_regardless_of_lm() {
    let mut g = Gte::default();
    set_data3(&mut g, 9, [u32::MAX, 1, 5]);
    g.write_data(8, 4096);
    set_control3(&mut g, 21, [i32::MAX, i32::MIN, 4]);
    run(&mut g, SF | LM | 0x11);
    check_mac_ir(&g, [0xffff_7fff, 32768, 4], true);
    assert_eq!(g.read_data(22), 0x0000_ff00);
    assert_eq!(g.read_control(31), 0xc5b0_0000);
    // An sf=0 delta of 2^32 narrows to zero before the IR check; 2^31
    // becomes negative and clamps to -32768. IR0=-1 reverses that step.
    set_data3(&mut g, 9, [0; 3]);
    g.write_data(8, u32::MAX);
    set_control3(&mut g, 21, [0x10_0000, 0x8_0000, 0xf_ffff]);
    run(&mut g, 0x11);
    check_mac_ir(&g, [0, 32768, 4096], false);
    assert_eq!(g.read_data(22), 0x00ff_ff00);
    assert_eq!(g.read_control(31), 0x8098_0000);
}

#[test]
fn fifo_clamps_after_signed_shift_and_gpl_can_underflow_mac44() {
    let mut g = Gte::default();
    g.write_data(6, 0x7dff_ffff);
    g.write_data(8, 1);
    set_data3(&mut g, 9, [u32::MAX, 4095, 4096]);
    run(&mut g, 0x3d);
    check_mac_ir(&g, [u32::MAX, 4095, 4096], false);
    // -1 SAR 4 is -1, not 0; 4095 SAR 4 is exactly 255.
    assert_eq!(g.read_data(22), 0x7dff_ff00);
    assert_eq!(g.read_control(31), 0x0028_0000); // RGB flags do not set summary
    g.write_data(8, (-4096i32) as u32);
    set_data3(&mut g, 9, [1, 0, 0]);
    set_data3(&mut g, 25, [0x8000_0000, 0, 0]);
    run(&mut g, SF | 0x3e);
    check_mac_ir(&g, [0x7fff_ffff, 0, 0], false);
    assert_eq!(g.read_control(31), 0x8920_0000);
    assert_eq!(g.read_data(22), 0x7d00_00ff);
}

#[test]
fn matrix_products_preserve_intermediate_overflow_and_cancellation() {
    let m = [[-32768, 32767, 123], [32767, -32768, -1], [42, -1, -32768]];
    let v = [-32768, -32768, 32767];
    for base in [0, 1 << 40, (1 << 43) - 1, -(1 << 43), (1 << 43) - (3 << 30)] {
        let mut reference = Gte::default();
        let mut actual = Gte::default();
        let bias = [base, -base - 1, 0];
        let expected = core::array::from_fn(|i| reference.dot(i, bias[i], m[i], v));
        assert_eq!(actual.matrix_product(m, v, bias), expected);
        assert_eq!(actual.ctrl, reference.ctrl);
    }
}
