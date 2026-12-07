use super::*;
use BusFault::{Unmapped, Unsupported};
use Width::{Byte, Half, Word};

#[test]
fn all_twelve_ram_windows_share_little_endian_storage_and_code() {
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.ram().len(), 0x0020_0000);
    bus.ram_mut()[0x001f_fffc..].copy_from_slice(&[0xef, 0xcd, 0xab, 0x89]);
    for segment in [0, 0x8000_0000, 0xa000_0000] {
        for mirror in 0..4 {
            let addr = segment + mirror * 0x0020_0000 + 0x001f_fffc;
            assert_eq!(bus.fetch32(addr), Ok(0x89ab_cdef));
            assert_eq!(bus.read(addr, Word), Ok(0x89ab_cdef));
            assert_eq!(bus.read(addr + 2, Half), Ok(0x89ab));
            assert_eq!(bus.read(addr + 3, Byte), Ok(0x89));
        }
    }
    bus.write(0x8040_0000, Half, 0xffff_4321).unwrap();
    bus.write(0xa07f_ffff, Byte, 0x9876_005a).unwrap();
    assert_eq!(&bus.ram()[..4], &[0x21, 0x43, 0, 0]);
    assert_eq!(bus.fetch32(0x001f_fffc), Ok(0x5aab_cdef));
}

#[test]
fn scratch_is_data_only_and_has_no_uncached_or_out_of_bounds_alias() {
    let mut bus = Ps1Bus::new().unwrap();
    bus.write(0x9f80_0000, Word, 0x1042_7698).unwrap();
    bus.write(0x1f80_03fe, Half, 0xfedc).unwrap();
    assert_eq!(bus.read(0x1f80_0000, Word), Ok(0x1042_7698));
    assert_eq!(bus.read(0x9f80_03ff, Byte), Ok(0xfe));
    assert_eq!(bus.fetch32(0x1f80_0000), Err(Unmapped));
    assert_eq!(bus.fetch32(0x9f80_03fc), Err(Unmapped));
    for addr in [0x1f80_0400, 0x9f80_0fff, 0xbf80_0000, 0xbf80_03ff] {
        assert_eq!(bus.read(addr, Byte), Err(Unmapped));
        assert_eq!(bus.write(addr, Byte, 0xff), Err(Unmapped));
    }
    assert_eq!(bus.read(0x9f80_0000, Word), Ok(0x1042_7698));
}

#[test]
fn holes_and_absent_firmware_or_devices_never_fall_through_to_ram() {
    let mut bus = Ps1Bus::new().unwrap();
    for addr in [
        0x0080_0000,
        0x8080_0000,
        0xa080_0000,
        0x2000_0000,
        0x4000_0000,
        0x6000_0000,
        0xc000_0000,
        0xe000_0000,
        0xffff_fffc,
    ] {
        assert_eq!(bus.read(addr, Word), Err(Unmapped));
        assert_eq!(bus.fetch32(addr), Err(Unmapped));
        assert_eq!(bus.write_masked32(addr, u32::MAX, 1), Err(Unmapped));
    }
    for addr in [0x1f80_1000, 0xbf80_10b0, 0x1f80_2000, 0xfffe_0130] {
        assert_eq!(bus.read(addr, Word), Err(Unsupported));
        assert_eq!(bus.write(addr, Word, u32::MAX), Err(Unsupported));
    }
    for rom in [0x1fc0_0000, 0x9fc7_fffc, 0xbfc0_0000] {
        assert_eq!(bus.fetch32(rom), Err(Unsupported));
        assert_eq!(bus.read(rom, Word), Err(Unsupported));
        assert_eq!(bus.write(rom, Word, 0), Err(Unsupported));
    }
    for vector in [0xa0, 0x8000_00b0, 0xa000_00c0] {
        assert_eq!(bus.fetch32(vector), Err(Unsupported));
        assert_eq!(bus.read(vector, Word), Ok(0));
    }
    assert_eq!(bus.read(0, Word), Ok(0));
}

#[test]
fn masked_writes_enable_exactly_the_selected_bytes_and_fail_atomically() {
    let mut bus = Ps1Bus::new().unwrap();
    for (dst, alias) in [(0x807f_fffc, 0x001f_fffc), (0x9f80_03fc, 0x1f80_03fc)] {
        for lanes in 0u8..=15 {
            bus.write(dst, Word, 0x4433_2211).unwrap();
            bus.write_masked32(dst, 0x8877_6655, lanes).unwrap();
            for lane in 0..4 {
                let word: u32 = if lanes & (1 << lane) == 0 {
                    0x4433_2211
                } else {
                    0x8877_6655
                };
                assert_eq!(bus.read(alias + lane, Byte), Ok((word >> (8 * lane)) & 255));
            }
        }
        for lanes in [0x10, 0x1f, 0x81, 0xff] {
            assert_eq!(bus.write_masked32(dst, 0, lanes), Err(Unsupported));
        }
        assert_eq!(bus.write_masked32(dst + 1, 0, 1), Err(Unsupported));
        assert_eq!(bus.write(dst + 3, Half, 0), Err(Unsupported));
        assert_eq!(bus.read(dst + 2, Word), Err(Unsupported));
        assert_eq!(bus.fetch32(dst + 2), Err(Unsupported));
        assert_eq!(bus.read(alias, Word), Ok(0x8877_6655));
    }
}

#[test]
fn gpu_ports_only_accept_whole_words_and_bad_accesses_do_not_advance_a_packet() {
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.read(GP1, Word), Ok(0x1480_2000));
    assert_eq!(bus.read(GP0, Word), Err(Unsupported));
    assert_eq!(bus.fetch32(GP1), Err(Unsupported));
    assert_eq!(bus.read(GP1 + 2, Half), Err(Unsupported));
    assert_eq!(bus.write_masked32(GP1, 0x0300_0000, 8), Err(Unsupported));
    bus.write_masked32(0xbf80_1810, 0x0200_00ff, 15).unwrap();
    assert_eq!(bus.write(GP0, Byte, 0), Err(Unsupported));
    assert_eq!(bus.write(GP0 + 2, Half, 0), Err(Unsupported));
    assert_eq!(bus.write_masked32(GP0, 0, 7), Err(Unsupported));
    bus.write(0x9f80_1810, Word, 0).unwrap();
    assert_eq!(bus.take_extra_ticks(), 0);
    bus.write(GP0, Word, 0x0002_0011).unwrap();
    assert_eq!(bus.take_extra_ticks(), 64);
    assert_eq!(bus.take_extra_ticks(), 0);
    assert_eq!(bus.read(0xbf80_1814, Word), Ok(0x1480_2000));
    bus.write(0x9f80_1814, Word, 0x0300_0000).unwrap();
    assert_eq!(bus.read(GP1, Word), Ok(0x1400_2000));
}

#[test]
fn fill_debt_accumulates_and_guest_gpu_resets_do_not_refund_work() {
    let mut bus = Ps1Bus::new().unwrap();
    for _ in 0..2 {
        for word in [0x0200_0000, 0, 0x01ff_03ff] {
            bus.write(GP0, Word, word).unwrap();
        }
        bus.write(GP1, Word, 0).unwrap();
    }
    assert_eq!(bus.take_extra_ticks(), 2 * 1024 * 511);
    assert_eq!(bus.take_extra_ticks(), 0);
}

#[test]
fn interrupt_and_timer_ports_are_16_bit_and_segment_aliased() {
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.read(0x1f80_1070, Word), Ok(0));
    bus.write(0xbf80_1074, Word, u32::MAX).unwrap();
    assert_eq!(bus.read(0x9f80_1074, Half), Ok(0x07ff));
    bus.write(0x9f80_1124, Half, 1).unwrap();
    bus.write(0x1f80_1120, Word, 0xaabb_cdef).unwrap();
    assert_eq!(bus.read(0xbf80_1120, Half), Ok(0xcdef));
    bus.write(0x1f80_1128, Word, 0xabcd_3456).unwrap();
    assert_eq!(bus.read(0x9f80_1128, Word), Ok(0x3456));
    for bad in [0x1f80_1072, 0x1f80_1102, 0x1f80_110c] {
        assert_eq!(bus.read(bad, Half), Err(Unsupported));
    }
    assert_eq!(bus.read(0x1f80_1124, Byte), Err(Unsupported));
    assert_eq!(bus.fetch32(0x1f80_1120), Err(Unsupported));
    assert_eq!(bus.write_masked32(0x1f80_1124, 0, 1), Err(Unsupported));
    assert_eq!(bus.read(0x1f80_1120, Word), Ok(0xcdef));
    bus.reset();
    assert_eq!(bus.read(0x1f80_1074, Half), Ok(0));
    assert_eq!(bus.read(0x1f80_1120, Word), Ok(0));
}

const DMA2: u32 = 0x1f80_10a0;
const DMA6: u32 = 0x1f80_10e0;
const DPCR: u32 = 0x1f80_10f0;
const DICR: u32 = 0x1f80_10f4;
const I_STAT: u32 = 0x1f80_1070;

#[test]
fn dma_register_masks_lanes_and_mirrors_do_not_corrupt_other_registers() {
    let mut b = Ps1Bus::new().unwrap();
    assert_eq!(b.read(DPCR, Word), Ok(0x0765_4321));
    for (base, mask) in [(DMA2, 0x7177_0703), (DMA6, 0x5100_0002)] {
        b.write(base, Word, 0xff20_31ef).unwrap();
        assert_eq!(b.read(base | 0xa000_0000, Word), Ok(0x0020_31ef));
        b.write(base + 4, Word, 0x1122_3344).unwrap();
        b.write(base + 6, Half, 0x5566).unwrap();
        b.write(base + 5, Byte, 0x77).unwrap();
        assert_eq!(b.read(base + 4, Word), Ok(0x5566_7744));
        assert_eq!(b.read(base + 7, Byte), Ok(0x55));
        b.write(base + 12, Word, u32::MAX).unwrap();
        assert_eq!(b.read(base + 8, Word), Ok(mask));
        assert_eq!(b.fetch32(base), Err(Unsupported));
    }
    assert_eq!(b.read(DPCR + 8, Word), Err(Unsupported));
    b.reset();
    assert_eq!(b.read(DMA6 + 8, Word), Ok(2));
    assert_eq!(b.read(DMA2 + 8, Word), Ok(0));
    assert_eq!(b.read(DICR, Word), Ok(0));
}

#[test]
fn dma_force_raises_irq3_on_edges_only_and_needs_its_own_acknowledgement() {
    let mut b = Ps1Bus::new().unwrap();
    b.write(DICR, Word, 0x0000_ffff).unwrap();
    assert_eq!(b.read(DICR, Word), Ok(0x8000_803f));
    assert_eq!(b.read(I_STAT, Half), Ok(8));
    b.write(I_STAT, Half, !8).unwrap();
    b.write(DICR, Word, 0x8000_8000).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(0));
    b.write(DICR + 1, Byte, 0).unwrap();
    assert_eq!(b.read(DICR, Word), Ok(0));
    b.write(DICR + 1, Byte, 0x80).unwrap();
    b.write(DICR, Word, 0).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(8));
}

#[test]
fn gouraud_gpuread_matches_all_pixels_of_the_scph5501_gep_capture() {
    let mut b = Ps1Bus::new().unwrap();
    let xy = |x: u32, y: u32| (y << 16) | x;
    for word in [
        0xe407_ffff,
        0x30ff_0000,
        xy(130, 384),
        0xff00,
        xy(131, 377),
        0xff,
    ] {
        b.write(GP0, Word, word).unwrap();
        assert_eq!(b.take_extra_ticks(), 0);
    }
    b.write(GP0, Word, xy(124, 380)).unwrap();
    assert_eq!(b.take_extra_ticks(), 24);
    let mut expected = [0u16; 14 * 13];
    let spans: &[(usize, usize, &[u16])] = &[
        (129, 378, &[0x02c9, 0x0b24]),
        (127, 379, &[0x0592, 0x0ded, 0x1648, 0x1e83]),
        (
            124,
            380,
            &[0x001f, 0x085b, 0x10b6, 0x1911, 0x216c, 0x29a7, 0x3202],
        ),
        (126, 381, &[0x2435, 0x2c90, 0x34cb, 0x3d26, 0x4582]),
        (127, 382, &[0x3c10, 0x484b, 0x50a6, 0x5901]),
        (129, 383, &[0x6425, 0x6c80]),
    ];
    for &(x, y, pixels) in spans {
        let start = (y - 374) * 14 + x - 122;
        expected[start..start + pixels.len()].copy_from_slice(pixels);
    }
    for word in [0xc000_0000, xy(122, 374), xy(14, 13)] {
        b.write(GP0, Word, word).unwrap();
    }
    for &[lo, hi] in expected.as_chunks::<2>().0 {
        assert_eq!(b.read(GP0, Word), Ok(u32::from(lo) | (u32::from(hi) << 16)));
    }
}

#[test]
fn direct_texture_gpuread_matches_scph5501_uvi_ramps_in_both_directions() {
    let mut b = Ps1Bus::new().unwrap();
    let xy = |x: u32, y: u32| x | (y << 16);
    for word in [
        0xe407_ffff,
        0xe100_0600,
        0xa000_0000,
        xy(768, 256),
        xy(256, 1),
    ] {
        b.write(GP0, Word, word).unwrap();
    }
    for u in (0..256u32).step_by(2) {
        b.write(GP0, Word, (0x4000 | u) | ((0x4001 | u) << 16))
            .unwrap();
    }
    for (from, to, expected) in [
        (
            0,
            255,
            [
                0, 16, 32, 48, 64, 80, 96, 112, 128, 143, 159, 175, 191, 207, 223, 239,
            ],
        ),
        (
            255,
            0,
            [
                255, 239, 223, 207, 191, 175, 159, 143, 128, 112, 96, 80, 64, 48, 32, 16,
            ],
        ),
        (0, 15, [0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14]),
    ] {
        for word in [
            0x2d00_0000,
            xy(20, 280),
            0xdead_0000 | from,
            xy(36, 280),
            0x011c_0000 | to,
            xy(20, 281),
            0xffff_0000 | from,
            xy(36, 281),
            0xffff_0000 | to,
        ] {
            b.write(GP0, Word, word).unwrap();
        }
        assert_eq!(b.take_extra_ticks(), 16);
        assert_eq!(b.read(GP1, Word).unwrap() & 0x7ff, 0x71c);
        for word in [0xc000_0000, xy(20, 280), xy(16, 1)] {
            b.write(GP0, Word, word).unwrap();
        }
        for &[low, high] in expected.as_chunks::<2>().0 {
            assert_eq!(b.read(GP0, Word), Ok(0x4000_4000 | low | (high << 16)));
        }
    }
}

#[test]
fn oversized_quad_halves_do_not_cancel_the_other_triangle() {
    let mut b = Ps1Bus::new().unwrap();
    let xy = |x: i32, y: u32| (y << 16) | (x as u32 & 0x7ff);
    for (case, vertices, y0, dx, covered) in [
        (0, [(0, 0), (16, 0), (0, 16), (-1016, 16)], 0, 0, 136),
        (1, [(-1016, 0), (16, 0), (0, 16), (16, 16)], 0, 0, 120),
        (2, [(-600, 0), (0, 0), (0, 32), (600, 32)], 8, 8, 256),
    ] {
        b.reset();
        for word in [
            0xe300_0000 | (y0 << 10),
            0xe400_000f | ((y0 + 15) << 10),
            0xe500_0000 | dx,
            0x2800_00ff,
        ] {
            b.write(GP0, Word, word).unwrap();
        }
        for (x, y) in vertices {
            b.write(GP0, Word, xy(x, y)).unwrap();
        }
        assert_eq!(b.take_extra_ticks(), covered);
        for word in [0xc000_0000, xy(0, y0), xy(16, 16)] {
            b.write(GP0, Word, word).unwrap();
        }
        for y in 0..16 {
            let pixel = |x| match case {
                0 if x + y >= 16 => 0,
                1 if x + y < 16 => 0,
                _ => 0x1fu32,
            };
            for x in (0..16).step_by(2) {
                assert_eq!(b.read(GP0, Word), Ok(pixel(x) | (pixel(x + 1) << 16)));
            }
        }
    }
}

#[test]
fn gpustat_line_parity_tracks_active_lines_and_display_origin_not_host_frames() {
    let mut bus = Ps1Bus::new().unwrap();
    let at_line = |line: u64| (line * 6825 * 225_792).div_ceil(715_909) as u32;
    bus.write(GP1, Word, 0x06c0_0200).unwrap();
    bus.write(GP1, Word, 0x0704_0010).unwrap();
    assert_eq!(bus.write(GP1, Word, 0x06c0_0201), Err(Unsupported));
    assert_eq!(bus.write(GP1, Word, 0x0704_0011), Err(Unsupported));
    bus.timing.advance(at_line(16));
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 0);
    bus.write(GP1, Word, 0x0500_0400).unwrap();
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 1);
    bus.timing.advance(at_line(17) - at_line(16));
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 0);
    bus.write(GP1, Word, 0x0500_0000).unwrap();
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 1);
    bus.timing.advance(at_line(257) - at_line(17));
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 0);
    assert_eq!(bus.read(0x1f80_1070, Half), Ok(1));
}

#[test]
fn machine_reset_preserves_ram_address_and_clears_data_display_packet_and_debt() {
    let mut bus = Ps1Bus::new().unwrap();
    let ram = bus.ram().as_ptr();
    bus.ram_mut().fill(0xda);
    bus.write(SCRATCH_BASE, Word, u32::MAX).unwrap();
    bus.write(SCRATCH_BASE + 1020, Word, u32::MAX).unwrap();
    for word in [0x02ff_ffff, 0, 0x0001_0001, 0x0200_00ff] {
        bus.write(GP0, Word, word).unwrap();
    }
    bus.write(GP1, Word, 0x0300_0000).unwrap();
    bus.reset();
    assert_eq!(bus.ram().as_ptr(), ram);
    assert!(bus.ram().iter().all(|&b| b == 0));
    assert_eq!(bus.read(SCRATCH_BASE, Word), Ok(0));
    assert_eq!(bus.read(SCRATCH_BASE + 1020, Word), Ok(0));
    assert_eq!(bus.read(GP1, Word), Ok(0x1480_2000));
    assert_eq!(bus.write(GP0, Word, 0xff00_0000), Err(Unsupported));
    assert_eq!(bus.take_extra_ticks(), 0);
    bus.write(GP1, Word, 0x0300_0000).unwrap();
    let mut frame = vec![u32::MAX; PIXELS];
    bus.scanout(frame.as_mut_slice().try_into().unwrap());
    assert!(frame.iter().all(|&p| p == 0));
}
