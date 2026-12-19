use super::*;

fn tables(mdec: &mut Mdec, scale: impl Fn(usize) -> i16) {
    mdec.write(0x4000_0001).unwrap();
    for _ in 0..32 {
        mdec.write(0x1010_1010).unwrap();
    }
    mdec.write(0x6000_0000).unwrap();
    for i in (0..64).step_by(2) {
        let pair = u32::from(scale(i) as u16) | (u32::from(scale(i + 1) as u16) << 16);
        mdec.write(pair).unwrap();
    }
}

fn dc(value: i16) -> u32 {
    0xfe00_0400 | (u32::from(value as u16) & 1023)
}

#[test]
fn measured_register_values_and_partial_table_reset() {
    let mut mdec = Mdec::new();
    assert_eq!(mdec.status(), 0x8004_0000);
    mdec.write(0x1e00_1234).unwrap();
    assert_eq!(mdec.status(), 0x8784_1234);
    mdec.control(0x8000_0000);
    mdec.control(0x6000_0000);
    mdec.write(0x4000_0001).unwrap();
    assert_eq!(mdec.status(), 0xb004_001f);
    for i in 0..32 {
        mdec.write(0x1122_3344).unwrap();
        assert_eq!(mdec.status() as u16, (30u16).wrapping_sub(i));
    }
    assert_eq!(mdec.status(), 0x8004_ffff);
    mdec.write(0x4000_0000).unwrap();
    mdec.write(0xaabb_ccdd).unwrap();
    mdec.control(0x8000_0000);
    assert_eq!(mdec.status(), 0x8004_0000);
    assert_eq!(
        &mdec.quant[0][..8],
        &[0xdd, 0xcc, 0xbb, 0xaa, 0x44, 0x33, 0x22, 0x11]
    );
    assert_eq!(&mdec.quant[1][..4], &[0x44, 0x33, 0x22, 0x11]);
}

#[test]
fn all_depths_and_signed_colour_with_programmed_dc_gain() {
    let mut mdec = Mdec::new();
    // With S[0,x] = 1/4 per pass and Q[0] = 16, a DC of N gives a uniform N.
    tables(&mut mdec, |i| if i < 8 { 0x4000 } else { 0 });
    for (command, words, expected) in [
        (0x2000_0001, 8, 0x9999_9999),
        (0x2c00_0001, 16, 0x1010_1010),
        (0x3000_0006, 48, 0x9090_9090),
        (0x3e00_0006, 32, 0x8842_8842),
    ] {
        mdec.write(command).unwrap();
        if (command >> 27) & 3 >= 2 {
            for value in [0, 0, 16, 16, 16, 16] {
                mdec.write(dc(value)).unwrap();
            }
            for _ in 0..4 * words {
                assert_eq!(mdec.read(), Ok(expected));
            }
        } else {
            mdec.write(dc(16)).unwrap();
            for _ in 0..words {
                assert_eq!(mdec.read(), Ok(expected));
            }
        }
        assert_eq!(mdec.status() >> 31, 1);
    }
}

#[test]
fn dma_prefix_matches_individual_reads_in_every_depth() {
    for command in [0x2000_0001, 0x2c00_0001, 0x3000_0006, 0x3e00_0006] {
        let setup = || {
            let mut mdec = Mdec::new();
            tables(&mut mdec, |i| if i < 8 { 0x4000 } else { 0 });
            mdec.control(0x6000_0000);
            mdec.write(command).unwrap();
            for value in [16, -16, 0, 16, 32, -32]
                .into_iter()
                .take((command & 0xffff) as usize)
            {
                mdec.write(dc(value)).unwrap();
            }
            mdec
        };
        let mut scalar = setup();
        let mut grouped = setup();
        let mut batches = 0;
        while grouped.dma_out() {
            let moved = grouped.drain_dma(11, |offset, value| {
                assert_eq!(scalar.dma_offset(), offset);
                assert_eq!(scalar.read(), Ok(value));
                true
            });
            if moved == 0 {
                assert_eq!(grouped.read(), scalar.read());
            } else {
                batches += 1;
                assert!((2..=11).contains(&moved));
            }
            assert_eq!(grouped.status(), scalar.status());
        }
        assert!(batches > 0);
        assert!(!scalar.dma_out());
    }
}

#[test]
fn signed_ac_skips_use_scan_order_and_qzero_uses_linear_order() {
    let mut mdec = Mdec::new();
    // This matrix scales the coefficient plane by 1/16 and leaves its axes intact.
    tables(&mut mdec, |i| if i % 9 == 0 { 0x4000 } else { 0 });
    for (q, hot) in [(1, 8), (0, 2)] {
        mdec.write(0x2c00_0002).unwrap();
        // DC 0 then skip a zero before AC -64. Two halfwords of end/padding.
        mdec.write((q << 10) | (0x07c0 << 16)).unwrap();
        mdec.write(0xfe00_fe00).unwrap();
        let mut plane = [0u8; 64];
        for dest in plane.as_chunks_mut::<4>().0 {
            dest.copy_from_slice(&mdec.read().unwrap().to_le_bytes());
        }
        let mut expected = [0u8; 64];
        expected[hot] = (-8i8) as u8;
        assert_eq!(plane, expected);
    }
}

#[test]
fn pending_output_applies_backpressure_and_reset_discards_partial_blocks() {
    let mut mdec = Mdec::new();
    mdec.control(0x6000_0000);
    mdec.write(0x2800_0030).unwrap();
    for _ in 0..33 {
        mdec.write(dc(0)).unwrap();
    }
    assert!(!mdec.dma_in());
    assert!(mdec.dma_out());
    assert_ne!(mdec.status() & (1 << 30), 0);
    for _ in 0..16 {
        assert_eq!(mdec.read(), Ok(0x8080_8080));
    }
    assert!(mdec.dma_in());
    mdec.control(0x8000_0000);
    mdec.write(0x2800_0001).unwrap();
    mdec.write(0x0001_0401).unwrap(); // declared length reached with no end marker
    assert!(!mdec.output_ready());
    mdec.write(0x2800_0001).unwrap();
    mdec.write(dc(0)).unwrap();
    assert_eq!(mdec.read(), Ok(0x8080_8080));
}

#[test]
#[ignore = "release host benchmark"]
fn desktop_mdec_macroblock_microbenchmark() {
    use std::{hint::black_box, time::Instant};
    let mut mdec = Mdec::new();
    tables(&mut mdec, |i| {
        let n = (i / 8) as f64;
        let x = (i % 8) as f64;
        let gain = if n == 0.0 { 2f64.sqrt() } else { 2.0 };
        ((gain * 16384.0 * ((2.0 * x + 1.0) * n * std::f64::consts::PI / 16.0).cos()).floor()
            as i32)
            .clamp(-32768, 32767) as i16
    });
    let start = Instant::now();
    for _ in 0..4096 {
        mdec.write(0x3800_000c).unwrap();
        for _ in 0..6 {
            mdec.write(black_box(0x0040_0450)).unwrap();
            mdec.write(0xfe00_0470).unwrap();
        }
        for _ in 0..128 {
            black_box(mdec.read().unwrap());
        }
    }
    println!(
        "MDEC RGB555 16x16 macroblock: {:.2} us",
        start.elapsed().as_secs_f64() * 1e6 / 4096.0
    );
}

#[test]
fn chroma_and_luminance_produce_interleaved_red_green_blue_bytes() {
    let mut mdec = Mdec::new();
    tables(&mut mdec, |i| if i < 8 { 0x4000 } else { 0 });
    mdec.write(0x3000_0006).unwrap();
    for v in [16, -16, 0, 16, 32, -32] {
        mdec.write(dc(v)).unwrap();
    }
    for y in [0i16, 16, 32, -32] {
        let rgb = [150 + y, 122 + y, 100 + y].map(|c| c as u8);
        for n in 0..48 {
            assert_eq!(
                mdec.read().unwrap().to_le_bytes(),
                core::array::from_fn(|i| rgb[(4 * n + i) % 3])
            );
        }
    }
}
