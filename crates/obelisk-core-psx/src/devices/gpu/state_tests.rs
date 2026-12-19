use super::*;

// SCPH-5501 gpustate captures: 01S10 (GP1(10h) indices), 02SEB (setting
// widths), 04SGN (NOPs), 06SIR (IRQ1) and 07SRS (GP1(00h)).
// https://psx.wiki/tests/gpu-state/

/// Loads GPUREAD by reading two uploaded pixels back, as the captures do.
fn load_latch(gpu: &mut Gpu, word: u32) {
    let pixels = [word as u16, (word >> 16) as u16];
    upload_row(gpu, 1000, 500, &pixels);
    assert_eq!(read(gpu, 1000, 500, 2, 1), pixels);
}

fn info(gpu: &mut Gpu, command: u32) -> u32 {
    gpu.write_gp1(command).unwrap();
    gpu.read_gp0().unwrap()
}

#[test]
fn info_indices_and_command_mirrors_match_the_01s10_capture() {
    let mut gpu = Gpu::new().unwrap();
    no_work(
        &mut gpu,
        &[0xe205_a5a5, 0xe304_b011, 0xe407_81f4, 0xe515_5923],
    );
    let found = [
        (2, 0x2bc5_a5a5),
        (3, 0x2bc4_b011),
        (4, 0x2bc7_81f4),
        (5, 0x2bd5_5923),
        (7, 2),
        (8, 0),
    ];
    let mut commands: Vec<(u32, Option<u32>)> = (0..0x20)
        .map(|index| {
            let value = found.iter().find(|&&(i, _)| i == index & 0xf);
            (0x1000_0000 | index, value.map(|&(_, value)| value))
        })
        .collect();
    commands.extend([
        (0x1000_0102, Some(0x2bc5_a5a5)),
        (0x1000_ff02, Some(0x2bc5_a5a5)),
        (0x10ff_fff2, Some(0x2bc5_a5a5)),
        (0x1080_0005, Some(0x2bd5_5923)),
        (0x1000_0027, Some(2)),
        (0x1100_0003, Some(0x2bc4_b011)),
        (0x1500_0003, Some(0x2bc4_b011)),
        (0x1f00_0003, Some(0x2bc4_b011)),
        (0x5000_0003, Some(0x2bc4_b011)),
        (0x9000_0003, Some(0x2bc4_b011)),
        (0xd000_0003, Some(0x2bc4_b011)),
        (0x5f00_0007, Some(2)),
    ]);
    for (command, expected) in commands {
        load_latch(&mut gpu, 0x2bcd_1234);
        match expected {
            Some(value) => {
                assert_eq!(info(&mut gpu, command), value, "{command:08x}");
                assert_eq!(gpu.read_gp0(), Ok(value));
            }
            // 01S10 read zero here, while gpu-info8 found an earlier info
            // value after info reads. Refused, leaving the latch alone.
            None => {
                assert_eq!(gpu.write_gp1(command), Err(BusFault::Unsupported));
                assert_eq!(gpu.read_gp0(), Ok(0x2bcd_1234), "{command:08x}");
            }
        }
    }
    // The capture continues from the last mirror's version value. A read is
    // a snapshot: changing E3h does not change GPUREAD.
    assert_eq!(info(&mut gpu, 0x1000_0003), 0x0004_b011);
    no_work(&mut gpu, &[0xe301_2345]);
    assert_eq!(gpu.read_gp0(), Ok(0x0004_b011));
    assert_eq!(info(&mut gpu, 0x1000_0003), 0x0001_2345);
    for latch in [0x7fff_7fff, 0] {
        load_latch(&mut gpu, latch);
        assert_eq!(info(&mut gpu, 0x1000_0007), 2);
        assert_eq!(info(&mut gpu, 0x1000_0008), 0);
        assert_eq!(info(&mut gpu, 0x1000_0002), 0x0005_a5a5);
    }
}

#[test]
fn info_returns_only_the_bits_each_setting_keeps_like_02seb() {
    let mut gpu = Gpu::new().unwrap();
    for (opcode, index, bits) in [(0xe2, 2, 20), (0xe3, 3, 20), (0xe4, 4, 20), (0xe5, 5, 22)] {
        for bit in 0..24 {
            load_latch(&mut gpu, 0);
            no_work(&mut gpu, &[(opcode << 24) | (1 << bit)]);
            let expected = if bit < bits { 1 << bit } else { 0 };
            assert_eq!(info(&mut gpu, 0x1000_0000 | index), expected);
        }
        load_latch(&mut gpu, 0);
        no_work(&mut gpu, &[(opcode << 24) | 0x00ff_ffff]);
        assert_eq!(info(&mut gpu, 0x1000_0000 | index), (1 << bits) - 1);
    }
}

#[test]
fn the_latch_starts_unknown_survives_drawing_and_refuses_info_during_readback() {
    let mut gpu = Gpu::new().unwrap();
    // Before anything sets it, neither GPUREAD nor a partial index is defined.
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    assert_eq!(gpu.write_gp1(0x1000_0002), Err(BusFault::Unsupported));
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    assert_eq!(info(&mut gpu, 0x1000_0008), 0);
    assert_eq!(info(&mut gpu, 0x1000_0002), 0);

    // 01S10: one word of a 4x1 readback, then GP1(10h) 7. The console showed
    // the version, then returned it again for the second transfer word. That
    // interleaving is refused, and the transfer continues.
    upload_row(&mut gpu, 0, 0, &[0x1111, 0x2222, 0x3333, 0x4444]);
    image(&mut gpu, 0xc000_0000, 0, xy(4, 1));
    assert_eq!(gpu.read_gp0(), Ok(0x2222_1111));
    assert_eq!(gpu.write_gp1(0x1000_0007), Err(BusFault::Unsupported));
    assert_eq!(gpu.status() & READ_READY, READ_READY);
    assert_eq!(gpu.read_gp0(), Ok(0x4444_3333));
    assert_eq!(gpu.status() & READ_READY, 0);

    // 01S10: the latch survives a command reset, a 4x1 rectangle and a fill.
    gpu.write_gp1(0x0100_0000).unwrap();
    assert_eq!(gpu.read_gp0(), Ok(0x4444_3333));
    submit(&mut gpu, &[0x6000_00ff, xy(0, 4), xy(4, 1)]);
    assert_eq!(gpu.read_gp0(), Ok(0x4444_3333));
    assert_eq!(fill(&mut gpu, 0xff, xy(0, 8), xy(16, 1)), 16);
    assert_eq!(gpu.read_gp0(), Ok(0x4444_3333));

    // 07SRS: after GP1(00h) GPUREAD read 00010001h, which no model explains
    // yet. Index 7 still reads the version, and indices 2-5 read zero.
    gpu.write_gp1(0x00ff_ffff).unwrap();
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    for index in 2..=5 {
        load_latch(&mut gpu, 0x2bcd_1234);
        gpu.write_gp1(0).unwrap();
        assert_eq!(info(&mut gpu, 0x1000_0000 | index), 0);
    }
    gpu.write_gp1(0).unwrap();
    no_work(&mut gpu, &[0xe304_b011]);
    assert_eq!(info(&mut gpu, 0x1000_0003), 0x0004_b011);
    assert_eq!(info(&mut gpu, 0x1000_0007), 2);
}

#[test]
fn gp0_1f_sets_gpustat_bit_24_until_acknowledged_and_signals_rising_edges() {
    let mut gpu = Gpu::new().unwrap();
    let idle = gpu.status();
    // 06SIR: GPUSTAT D606200F became D706200F.
    assert_eq!(gpu.write_now(0x1f00_0000), Ok(0));
    assert_eq!(gpu.status(), idle | IRQ_REQUEST);
    assert!(gpu.take_irq_edge());
    assert!(!gpu.take_irq_edge());
    // A command reset keeps it; GP1(02h) clears it, parameter bits ignored.
    gpu.write_gp1(0x0100_0000).unwrap();
    assert_eq!(gpu.status(), idle | IRQ_REQUEST);
    gpu.write_gp1(0x02ff_ffff).unwrap();
    assert_eq!(gpu.status(), idle);
    assert!(!gpu.take_irq_edge());
    // GP0(1Fh) ignores its parameter bits too.
    assert_eq!(gpu.write_now(0x1fff_ffff), Ok(0));
    assert!(gpu.take_irq_edge());
    // Repeating it before GP1(02h) raised no new I_STAT bit 1 in 06SIR.
    assert_eq!(gpu.write_now(0x1f00_0000), Ok(0));
    assert!(!gpu.take_irq_edge());
    gpu.write_gp1(0x0200_0000).unwrap();
    assert_eq!(gpu.write_now(0x1f00_0000), Ok(0));
    assert!(gpu.take_irq_edge());
    // 07SRS: GP1(00h) leaves GPUSTAT 14802000h.
    gpu.write_gp1(0).unwrap();
    assert_eq!(gpu.status(), 0x1480_2000);
    // It takes no parameter: the next word is a command.
    assert_eq!(gpu.write_now(0x1f00_0000), Ok(0));
    assert_eq!(fill(&mut gpu, 0xff, 0, xy(16, 1)), 16);
    assert_eq!(gpu.vram[0], 0x001f);
}

#[test]
fn captured_nop_opcodes_take_no_parameter_and_change_no_state() {
    let mut gpu = Gpu::new().unwrap();
    load_latch(&mut gpu, 0x001f_001f);
    no_work(
        &mut gpu,
        &[
            0xe100_0155,
            0xe205_a5a5,
            0xe300_0000,
            0xe400_0000 | area(1023, 511),
            0xe500_0801,
            0xe600_0001,
        ],
    );
    let state = |gpu: &Gpu| {
        let regs = &gpu.regs;
        (
            gpu.status(),
            regs.texture_window,
            regs.drawing.top_left,
            regs.drawing.bottom_right,
            regs.drawing.offset,
        )
    };
    // 04SGN words, plus the 16RSK opcodes.
    for word in [
        0x0000_0000,
        0x00ff_ffff,
        0x04ff_ffff,
        0x0800_abcd,
        0x10ff_ffff,
        0x1eff_ffff,
        0xe0ff_ffff,
        0xe7ff_ffff,
        0xe8ff_ffff,
        0xefff_ffff,
        0x0400_0000,
        0x1e00_0000,
        0xe000_0000,
        0xe700_0000,
        0xef00_0000,
    ] {
        let before = state(&gpu);
        assert_eq!(gpu.write_now(word), Ok(0));
        assert_eq!(state(&gpu), before, "{word:08x}");
        assert_eq!(gpu.read_gp0(), Ok(0x001f_001f));
        // As in 16RSK, a tile right after it draws all of its pixels.
        assert_eq!(submit(&mut gpu, &[0x6000_00ff, xy(2, 2), xy(4, 4)]), 16);
    }
}
