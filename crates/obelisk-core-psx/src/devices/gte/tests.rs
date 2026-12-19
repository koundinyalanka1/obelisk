use super::*;

mod gdv;
#[cfg(gte_vectors)]
mod test_all;

fn xy(x: i16, y: i16) -> u32 {
    u32::from(x as u16) | (u32::from(y as u16) << 16)
}

fn scene() -> Gte {
    let mut g = Gte::default();
    // A +90-degree Z rotation, then (+2,+4,0). Three distinct perspective
    // scales: 1/2, 1, 1/4. No rounded division is needed for this oracle.
    for (i, value) in [
        (0, xy(0, -4096)),
        (1, xy(0, 4096)),
        (4, 4096),
        (5, 2),
        (6, 4),
        (24, 100 << 16),
        (25, 80 << 16),
        (26, 16),
        (27, (-2_i32) as u32),
        (28, 0x80_0000),
        (29, 0x400),
        (30, 0x400),
    ] {
        g.write_control(i, value);
    }
    for (i, value) in [xy(4, -8), 32, xy(-2, 6), 16, xy(6, 2), 64]
        .into_iter()
        .enumerate()
    {
        g.write_data(i as u8, value);
    }
    g.write_data(19, 0xabcd);
    g
}

#[test]
fn register_masks_fifo_mirrors_conversions_and_sign_counts_are_architectural() {
    let mut g = Gte::default();
    for i in 0..32 {
        g.write_control(i, 0xaa55_8642);
        let expected = match i {
            4 | 12 | 20 | 26 | 27 | 29 | 30 => 0xffff_8642,
            31 => 0xaa55_8000,
            _ => 0xaa55_8642,
        };
        assert_eq!(g.read_control(i), expected, "control {i}");
    }
    for (i, expected) in [(31, 0), (22, 1 << 22), (12, 1 << 12), (13, 0x8000_2000)] {
        g.write_control(31, 1 << i);
        assert_eq!(g.read_control(31), expected);
    }
    for i in 0..=27 {
        g.write_data(i, 0x55aa_fedc);
        let expected = match i {
            1 | 3 | 5 | 8..=11 => 0xffff_fedc,
            7 | 16..=19 => 0xfedc,
            _ => 0x55aa_fedc,
        };
        assert_eq!(g.read_data(i), expected, "data {i}");
    }
    for (i, value) in [(12, 1), (13, 2), (14, 3), (15, 4)] {
        g.write_data(i, value);
    }
    assert_eq!([12, 13, 14, 15].map(|i| g.read_data(i)), [2, 3, 4, 4]);
    g.write_data(14, 5);
    assert_eq!([12, 13, 14, 15].map(|i| g.read_data(i)), [2, 3, 5, 5]);
    g.write_data(28, 0xffff_c46f);
    assert_eq!(
        [9, 10, 11].map(|i| g.read_data(i)),
        [15 << 7, 3 << 7, 17 << 7]
    );
    g.write_data(29, 0);
    assert_eq!(g.read_data(29), 0x446f);
    g.write_data(9, 0xffff);
    g.write_data(10, 0x7fff);
    assert_eq!(g.read_data(28), (17 << 10) | (31 << 5));
    for (value, count) in [
        (0, 32),
        (1, 31),
        (0x7fff_ffff, 1),
        (0x8000_0000, 1),
        (0xf700_0000, 4),
        (u32::MAX, 32),
    ] {
        g.write_data(30, value);
        g.write_data(31, 0);
        assert_eq!((g.read_data(30), g.read_data(31)), (value, count));
    }
    // Register moves don't adjust calculation flags.
    assert_eq!(g.read_control(31), 0x8000_2000);
}

#[test]
fn rotate_translate_project_winding_and_ordering_depth_share_the_real_fifos() {
    let mut g = scene();
    assert!(g.command(0x028_0030));
    assert_eq!(
        [12, 13, 14].map(|i| g.read_data(i)),
        [xy(105, 84), xy(96, 82), xy(100, 82)]
    );
    assert_eq!(
        [16, 17, 18, 19].map(|i| g.read_data(i)),
        [0xabcd, 32, 16, 64]
    );
    assert_eq!([25, 26, 27].map(|i| g.read_data(i)), [0, 10, 64]);
    assert_eq!((g.read_data(24), g.read_data(8)), (0x7f_8000, 0x7f8));
    assert_eq!(g.read_control(31), 0);
    assert!(g.command(0x140_0006));
    assert_eq!(g.read_data(24), 8);
    assert!(g.command(0x158_002d));
    assert_eq!((g.read_data(24), g.read_data(7)), (112 * 1024, 28));
    assert!(g.command(0x168_002e));
    assert_eq!(g.read_data(7), (0xabcd + 112) / 4);
    assert!(g.command(0x018_0001));
    assert_eq!(
        [12, 13, 14].map(|i| g.read_data(i)),
        [xy(96, 82), xy(100, 82), xy(105, 84)]
    );
    assert_eq!([16, 17, 18, 19].map(|i| g.read_data(i)), [32, 16, 64, 32]);
}

#[test]
fn near_plane_and_ir3_flag_use_distinct_depth_limits() {
    let mut g = Gte::default();
    g.write_control(4, 4096);
    g.write_data(1, 9);
    assert!(g.command(0x01)); // sf=0: MAC3=9<<12, IR3 clamps, but Z=9 is in range
    assert_eq!([11, 19, 27].map(|i| g.read_data(i)), [32767, 9, 9 << 12]);
    assert_eq!(g.read_control(31), 0);
    g.write_data(1, u32::MAX);
    assert!(g.command(0x8_0401)); // lm=1, behind camera: SZ3=0, divide saturates
    assert_eq!([11, 19, 27].map(|i| g.read_data(i)), [0, 0, u32::MAX]);
    assert_eq!(g.read_control(31), 0x8006_0000);
    g.write_control(26, 0xfffe);
    assert_eq!(g.read_control(26), 0xffff_fffe);
    g.write_data(1, 0x7fff);
    assert!(g.command(0x8_0001)); // H=2*SZ3 exactly: overflow
    assert_eq!(g.read_control(31), 0x8002_0000);
    g.write_control(7, 1);
    assert!(g.command(0x8_0001)); // H<2*SZ3; only IR3 exceeds signed range
    assert_eq!(g.read_control(31), 1 << 22);
}

#[test]
fn mac0_wrap_is_not_used_to_clamp_otz_and_unknown_commands_do_not_commit() {
    let mut g = Gte::default();
    for i in 16..20 {
        g.write_data(i, 0xffff);
    }
    for (scale, otz, flags) in [(32767, 65535, 0x8005_0000), (-32768, 0, 0x8004_8000)] {
        g.write_control(30, scale as u32);
        assert!(g.command(0x2e));
        assert_eq!(g.read_data(7), otz);
        assert_eq!(g.read_data(24), (i64::from(scale) * 4 * 65535) as u32);
        assert_eq!(g.read_control(31), flags);
    }
    let (data, ctrl) = (g.data, g.ctrl);
    assert!(!g.command(0x3b));
    assert_eq!((g.data, g.ctrl), (data, ctrl));
}

#[test]
fn screen_and_mac0_clipping_accumulate_across_three_vertices() {
    let mut g = Gte::default();
    g.write_control(0, 4096);
    g.write_control(2, 4096);
    g.write_control(4, 4096);
    g.write_control(26, 2);
    g.write_data(0, xy(i16::MAX, i16::MIN));
    g.write_data(1, 1);
    g.write_data(3, 4);
    g.write_data(5, 4);
    assert!(g.command(0x8_0030));
    assert_eq!(
        [12, 13, 14].map(|i| g.read_data(i)),
        [xy(1023, -1024), 0, 0]
    );
    assert_eq!(g.read_control(31), 0x8003_e000);
    assert!(g.command(6)); // FLAG clears on next known command
    assert_eq!(g.read_control(31), 0);
}

#[test]
#[ignore = "release host command throughput; not emulated latency"]
fn desktop_rtpt_microbenchmark() {
    use std::{hint::black_box, time::Instant};
    const COMMANDS: usize = 200_000;
    let mut g = scene();
    let command = 0x28_0030;
    for _ in 0..128 {
        assert!(g.issue(command));
    }
    let start = Instant::now();
    for _ in 0..COMMANDS {
        assert!(black_box(&mut g).issue(black_box(command)));
    }
    let elapsed = start.elapsed();
    assert_eq!(g.read_data(14), xy(100, 82));
    assert_eq!(g.read_control(31), 0);
    println!(
        "{COMMANDS} RTPT commands, 3 rotated and projected vertices each: {:.2} host ns/command (no CPU decode, GPU or frontend)",
        elapsed.as_secs_f64() * 1.0e9 / COMMANDS as f64
    );
}
