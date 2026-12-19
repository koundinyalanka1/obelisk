use super::*;
use crate::devices::raster::PIXELS;
use BusFault::{Unmapped, Unsupported};
use Width::{Byte, Half, Word};
use cpu_r3000a::PlainMemory;

#[test]
fn all_twelve_ram_windows_share_little_endian_storage_and_code() {
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.ram().len(), 0x0020_0000);
    bus.ram_mut()[0x001f_fffc..].copy_from_slice(&[0xef, 0xcd, 0xab, 0x89]);
    for segment in [0, 0x8000_0000, 0xa000_0000] {
        for mirror in 0..4 {
            let addr = segment + mirror * 0x0020_0000 + 0x001f_fffc;
            assert_eq!(
                bus.ram_word_mut(addr).copied(),
                Some(0x89ab_cdefu32.to_le_bytes())
            );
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
fn a_burst_observes_an_instruction_replaced_through_another_ram_mirror() {
    use cpu_r3000a::Cpu;

    let mut bus = Ps1Bus::new().unwrap();
    bus.install_bios(vec![0; 512 * 1024].into_boxed_slice(), false);
    for start in [0x100, 0x8020_0100, 0xa060_0100, 0x801f_fffc] {
        let mut cpu = Cpu::new(start);
        // Replace the very next word, including across a 2 MiB boundary.
        bus.write(start, Word, 0xac82_0004).unwrap(); // sw r2,4(r4)
        bus.write(start + 4, Word, 0x2405_0001).unwrap(); // addiu r5,zero,1
        cpu.set_reg(4, 0xa040_0000 | (start & 0x001f_ffff));
        cpu.set_reg(2, 0x2405_002a); // addiu r5,zero,42
        assert_eq!(cpu.run_plain_until_scalar(&mut bus, 2), (2, None));
        assert_eq!(cpu.reg(5), 42);
        assert_eq!(cpu.pc(), start + 8);
    }
}

#[test]
fn instruction_words_stay_live_across_dram_modes_vectors_and_aliases() {
    let mut bus = Ps1Bus::new().unwrap();
    for (mode, bytes) in [(1 << 11, 2 << 20), (1 << 9, 4 << 20), (0xa00, 8 << 20)] {
        bus.write(DRAM_CTRL, Word, mode).unwrap();
        for offset in [0x9c, 0xa0, 0xb0, 0xc0, 0xc4, 0x0001_0000, 0x001f_fffc] {
            let word = 0x1234_0000 ^ offset;
            bus.write(0xa000_0000 | offset, Word, word).unwrap();
            let direct = !matches!(offset, 0xa0 | 0xb0 | 0xc0);
            for segment in [0, 0x8000_0000, 0xa000_0000] {
                for mirror in 0..4 {
                    let address = mirror * 0x20_0000 + offset;
                    let pc = segment | address;
                    let expected = (direct && address < bytes).then_some(word);
                    assert_eq!(bus.instruction(pc), expected);
                    assert_eq!(bus.instruction(pc + 1), None);
                }
            }
            for segment in [
                0x2000_0000,
                0x4000_0000,
                0x6000_0000,
                0xc000_0000,
                0xe000_0000,
            ] {
                assert_eq!(bus.instruction(segment | offset), None);
            }
        }
        // No block or prefetched instruction may survive a mirrored write.
        bus.write(0xc4, Word, 0x1020_3040).unwrap();
        assert_eq!(bus.instruction(0x8000_00c4), Some(0x1020_3040));
        bus.write(0xa000_00c6, Half, 0x5566).unwrap();
        assert_eq!(bus.instruction(0xc4), Some(0x5566_3040));
    }
    bus.install_bios(vec![0; 512 * 1024].into_boxed_slice(), false);
    for vector in [0xa0, 0xb0, 0xc0] {
        bus.write(vector, Word, 0x1234_5678).unwrap();
        assert_eq!(bus.instruction(0x8000_0000 | vector), Some(0x1234_5678));
    }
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
    for addr in [0x1f80_1040, 0xbf80_10d0, 0xfffe_0134] {
        assert_eq!(bus.read(addr, Word), Err(Unsupported));
        assert_eq!(bus.write(addr, Word, u32::MAX), Err(Unsupported));
    }
    // An unattached expansion device discards writes of every width.
    assert_eq!(bus.write(0x1f80_2000, Word, u32::MAX), Ok(()));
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

#[cfg(feature = "geometry-timing")]
#[test]
fn gpustat_fast_reads_follow_the_beam_and_busy_deadline() {
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.stable_load(GP1, Word), Some(0x1480_2000));
    let start = bus.io.timing.ticks_to_edge();
    bus.io.timing.advance(start);
    assert_eq!(bus.stable_load(GP1, Word), Some(0x1480_2000));
    assert_eq!(bus.read(GP1, Word).unwrap(), 0x1480_2000);
    for addr in [GP1, 0x9f80_1814, 0xbf80_1814] {
        assert_eq!(bus.stable_load(addr, Word), Some(0x1480_2000));
        assert_eq!(bus.stable_load(addr, Half), None);
        assert_eq!(bus.stable_load(addr, Byte), None);
    }
    for addr in [GP0, GP1 + 2, 0x3f80_1814, 0xdf80_1814] {
        assert_eq!(bus.stable_load(addr, Word), None);
    }
    bus.write(GP1, Word, 0x0300_0000).unwrap();
    for value in [0x0200_00ff, 0, 0x0002_0011] {
        bus.write(GP0, Word, value).unwrap();
    }
    let cost = bus.gpu.ticks_to_event();
    assert_eq!(cost, 14);
    let ready = 1 << 26;
    assert_eq!(bus.stable_load(GP1, Word).unwrap() & ready, 0);
    bus.advance_gpu(cost - 1).unwrap();
    assert_eq!(bus.stable_load(GP1, Word).unwrap() & ready, 0);
    bus.advance_gpu(1).unwrap();
    assert_eq!(bus.stable_load(GP1, Word), Some(0x1400_2000));
    let end = bus.io.timing.ticks_to_event();
    bus.io.timing.advance(end);
    assert_eq!(bus.stable_load(GP1, Word), None);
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
    assert_eq!(bus.finish_gpu(), 0);
    bus.write(GP0, Word, 0x0002_0011).unwrap();
    // A 32x2 fill: two rows of 4.8 plus two blocks of 1.016 ticks.
    assert_eq!(bus.finish_gpu(), 14);
    assert_eq!(bus.gpu.take_drawn(), 64);
    assert_eq!(bus.finish_gpu(), 0);
    assert_eq!(bus.read(0xbf80_1814, Word), Ok(0x1480_2000));
    bus.write(0x9f80_1814, Word, 0x0300_0000).unwrap();
    assert_eq!(bus.read(GP1, Word), Ok(0x1400_2000));
}

#[test]
fn a_discarded_gpuread_needs_no_latch_but_still_advances_a_readback() {
    // libgpu probes the GPU with `lw $zero, GP0` before any value has been
    // latched. The read happens; only its value is unknown.
    let mut bus = Ps1Bus::new().unwrap();
    assert_eq!(bus.read_discarded(GP0, Word), Ok(()));
    assert_eq!(bus.read(GP0, Word), Err(Unsupported));
    assert_eq!(bus.read_discarded(GP0, Byte), Err(Unsupported));
    for word in [0xa000_0000, 0, 0x0001_0004, 0x0002_0001, 0x0004_0003] {
        bus.write(GP0, Word, word).unwrap();
    }
    bus.finish_gpu();
    for word in [0xc000_0000, 0, 0x0001_0004] {
        bus.write(GP0, Word, word).unwrap();
    }
    // The discarded read consumes the first word of the transfer.
    assert_eq!(bus.read_discarded(GP0, Word), Ok(()));
    assert_eq!(bus.read(GP0, Word), Ok(0x0004_0003));
    assert_eq!(bus.read_discarded(GP0, Word), Ok(()));
    assert_eq!(bus.read(GP0, Word), Ok(0x0004_0003));
    // Other ports read as usual.
    assert_eq!(bus.read_discarded(GP1, Word), Ok(()));
    assert_eq!(bus.read_discarded(GP1 + 2, Half), Err(Unsupported));
}

#[test]
fn queued_fills_add_gpu_time_and_a_guest_reset_ends_it_at_once() {
    let mut bus = Ps1Bus::new().unwrap();
    let fill = [0x0200_0000, 0, 0x01ff_03ff];
    for word in fill.into_iter().chain(fill) {
        bus.write(GP0, Word, word).unwrap();
    }
    // The first fill is drawing and the second waits in the FIFO, so
    // neither bit 26 (ready for a command) nor bit 28 (FIFO empty) is set.
    assert_eq!(bus.read(GP1, Word), Ok(0x0080_2000));
    assert_eq!(bus.finish_gpu(), 2 * 35_666);
    assert_eq!(bus.read(GP1, Word), Ok(0x1480_2000));
    for word in fill {
        bus.write(GP0, Word, word).unwrap();
    }
    assert_eq!(bus.read(GP1, Word), Ok(0x1080_2000));
    bus.write(GP1, Word, 0).unwrap();
    assert_eq!(bus.read(GP1, Word), Ok(0x1480_2000));
    assert_eq!(bus.finish_gpu(), 0);
}

// 06SIR: GP0(1Fh) behind a fill set I_STAT bit 1 when the fill finished.
#[test]
fn a_queued_gp0_1f_latches_irq1_when_the_gpu_reaches_it() {
    let mut bus = Ps1Bus::new().unwrap();
    for word in [0x0200_0000, 0, 0x0001_0010, 0x1f00_0000] {
        bus.write(GP0, Word, word).unwrap();
    }
    assert_eq!(bus.read(I_STAT, Word), Ok(0));
    // The 16x1 fill takes 6 ticks.
    bus.advance_gpu(5).unwrap();
    assert_eq!(bus.read(I_STAT, Word), Ok(0));
    bus.advance_gpu(1).unwrap();
    assert_eq!(bus.read(I_STAT, Word), Ok(2));
    assert_eq!(bus.read(GP1, Word), Ok(0x1580_2000));
}

#[test]
fn timer_padding_has_no_storage_and_ends_before_the_locked_io_gap() {
    let mut bus = Ps1Bus::new().unwrap();
    bus.write(0x1f80_1128, Half, 0x789a).unwrap();
    for phys in [
        0x1f80_1102,
        0x1f80_1106,
        0x1f80_110a,
        0x1f80_110c,
        0x1f80_1112,
        0x1f80_1116,
        0x1f80_111a,
        0x1f80_1122,
        0x1f80_1126,
        0x1f80_112a,
        0x1f80_1132,
        0x1f80_113e,
    ] {
        bus.write(phys, Half, 0xbeef).unwrap();
        assert_eq!(bus.read(phys, Half), Ok(0));
    }
    for alias in [0x1f80_1130, 0x9f80_1130, 0xbf80_1130] {
        bus.write(alias, Word, u32::MAX).unwrap();
        bus.write_masked32(alias, u32::MAX, 0b0011).unwrap();
        assert_eq!(bus.read(alias, Word), Ok(0x30));
        assert_eq!(bus.read(alias, Half), Ok(0x30));
        assert_eq!(bus.read(alias + 1, Byte), Ok(0));
    }
    assert_eq!(bus.read(0x1f80_113f, Byte), Ok(0));
    assert_eq!(bus.read(0x1f80_1128, Half), Ok(0x789a));
    assert_eq!(bus.read(0x1f80_1140, Half), Err(Unmapped));
    bus.write(CACHE_CONTROL, Word, 0).unwrap();
    assert_eq!(bus.read(0x1f80_1130, Half), Err(Unsupported));
    assert_eq!(bus.read_discarded(0x1f80_1130, Half), Ok(()));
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
    assert_eq!(bus.read(0x1f80_1072, Half), Err(Unsupported));
    assert_eq!(bus.read(0x1f80_1124, Byte), Err(Unsupported));
    assert_eq!(bus.fetch32(0x1f80_1120), Err(Unsupported));
    assert_eq!(bus.write_masked32(0x1f80_1124, 0, 1), Err(Unsupported));
    assert_eq!(bus.read(0x1f80_1120, Word), Ok(0xcdef));
    bus.reset();
    assert_eq!(bus.read(0x1f80_1074, Half), Ok(0));
    assert_eq!(bus.read(0x1f80_1120, Word), Ok(0));
}

#[test]
fn batched_load_stops_before_a_read_clear_timer_register() {
    use cpu_r3000a::{Cpu, Step};

    let mut bus = Ps1Bus::new().unwrap();
    let mut cpu = Cpu::new(0);
    bus.write(0, Word, 0x3c02_1f80).unwrap(); // lui r2,0x1f80
    bus.write(4, Word, 0x8c43_1104).unwrap(); // lw r3,0x1104(r2)
    bus.write(0x1f80_1108, Word, 2).unwrap(); // timer 0 target
    bus.io.advance(3).unwrap();

    let (retired, word) = cpu.run_plain_until_scalar(&mut bus, 3);
    assert_eq!((retired, word), (1, Some(0x8c43_1104)));
    assert_eq!(cpu.pc(), 4);
    let mut gte = crate::devices::gte::GtePort::default();
    assert_eq!(
        cpu.step_after_plain(&mut bus, &mut gte, word),
        Step::Retired
    );
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(cpu.step(&mut bus), Step::Retired);
    assert_ne!(cpu.reg(3) & (1 << 11), 0);
    assert_eq!(bus.read(0x1f80_1104, Word).unwrap() & (1 << 11), 0);
}

#[test]
fn batched_store_with_isolated_cache_leaves_the_ram_word_intact() {
    use cpu_r3000a::{Cpu, Step};

    let mut bus = Ps1Bus::new().unwrap();
    let mut cpu = Cpu::new(0);
    bus.write(0, Word, 0x4081_6000).unwrap(); // mtc0 r1,Status
    bus.write(4, Word, 0xac00_0100).unwrap(); // sw zero,0x100(zero)
    bus.write(0x100, Word, 0xdead_beef).unwrap();
    cpu.set_reg(1, 1 << 16);
    assert_eq!(cpu.step(&mut bus), Step::Retired);
    assert_eq!(cpu.run_plain_until_scalar(&mut bus, 1), (1, None));
    assert_eq!(bus.read(0x100, Word), Ok(0xdead_beef));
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

const DMA4: u32 = 0x1f80_10c0;
const SPU_IRQ_ADDRESS: u32 = 0x1f80_1da4;
const SPU_TRANSFER_ADDRESS: u32 = 0x1f80_1da6;
const SPUCNT: u32 = 0x1f80_1daa;
const SPU_RAM_CONTROL: u32 = 0x1f80_1dac;
const SPUSTAT: u32 = 0x1f80_1dae;

/// Runs DMA and the SPU for `ticks` clocks as the machine loop does: a DMA
/// word costs its ticks, an idle step one. Returns the words DMA moved.
fn run_spu(b: &mut Ps1Bus, ticks: u32) -> u32 {
    let (mut words, mut left) = (0, ticks);
    while left != 0 {
        let cost = match b.step_dma().unwrap() {
            Some(cost) => {
                words += 1;
                cost
            }
            None => 1,
        };
        b.io.advance_spu(cost);
        left = left.saturating_sub(cost);
    }
    words
}

/// Selects the retail sound RAM size and a control value, and runs until
/// the SPU applies it at the next 44.1 kHz sample, as on the console.
fn spu_control(b: &mut Ps1Bus, value: u32) {
    b.write(SPU_RAM_CONTROL, Half, 4).unwrap();
    b.write(SPUCNT, Half, value).unwrap();
    for _ in 0..=768 {
        if b.read(SPUSTAT, Half).unwrap() & 0x3f == value & 0x3f {
            return;
        }
        run_spu(b, 1);
    }
    panic!("SPUCNT {value:#x} was not applied");
}

#[test]
fn dma4_moves_a_block_through_the_spu_fifo_both_ways_and_raises_irq9() {
    let mut b = Ps1Bus::new().unwrap();
    let words: [u32; 16] =
        core::array::from_fn(|i| 0x0101_0000u32.wrapping_mul(i as u32 + 1) | (0xa50 + i as u32));
    for (i, word) in words.iter().enumerate() {
        b.write(0x1000 + 4 * i as u32, Word, *word).unwrap();
    }
    b.write(DPCR, Word, 0x0765_4321 | 8 << 16).unwrap();
    b.write(DICR, Word, 0x0090_0000).unwrap();
    // DMA write: one block of 16 words fills the 32-halfword FIFO at once;
    // the SPU then stores one halfword every 24 clocks. Sound RAM from
    // 0x1000 on is past the capture buffers, which the SPU rewrites.
    b.write(SPU_TRANSFER_ADDRESS, Half, 0x200).unwrap();
    spu_control(&mut b, 0x8020);
    assert_eq!(b.read(SPUSTAT, Half), Ok(0x2a0));
    b.write(DMA4, Word, 0x1000).unwrap();
    b.write(DMA4 + 4, Word, 0x0001_0010).unwrap();
    b.write(DMA4 + 8, Word, 0x0100_0201).unwrap();
    assert_eq!(run_spu(&mut b, 16), 16);
    assert_eq!(b.read(DMA4 + 8, Word), Ok(0x0000_0201));
    assert_eq!(b.read(DICR, Word), Ok(0x9090_0000));
    assert_eq!(b.read(I_STAT, Half), Ok(1 << 3));
    b.write(I_STAT, Half, 0).unwrap();
    b.write(DICR, Word, 0x1090_0000).unwrap();
    assert_eq!(b.read(SPUSTAT, Half), Ok(0x420));
    run_spu(&mut b, 24 * 32);
    assert_eq!(b.read(SPUSTAT, Half), Ok(0x2a0));

    // DMA reads need the SPU_DELAY DMA timing override software sets for
    // them, 0x220931e1 rather than the BIOS 0x200931e1.
    b.write(0x1f80_1014, Word, 0x2209_31e1).unwrap();
    b.write(SPU_TRANSFER_ADDRESS, Half, 0x200).unwrap();
    // IRQ9 when the transfer reaches sound RAM 0x1010, the fifth word.
    b.write(SPU_IRQ_ADDRESS, Half, 0x202).unwrap();
    spu_control(&mut b, 0x8070);
    b.write(DMA4, Word, 0x2000).unwrap();
    b.write(DMA4 + 4, Word, 0x0001_0010).unwrap();
    b.write(DMA4 + 8, Word, 0x0100_0200).unwrap();
    // The read FIFO fills before DREQ.
    assert_eq!(run_spu(&mut b, 24 * 32 - 1), 0);
    assert_eq!(b.read(I_STAT, Half), Ok(1 << 9));
    assert_eq!(b.read(SPUSTAT, Half).map(|s| s & 0x40), Ok(0x40));
    assert_eq!(run_spu(&mut b, 17), 16);
    for (i, word) in words.iter().enumerate() {
        assert_eq!(b.read(0x2000 + 4 * i as u32, Word), Ok(*word), "word {i}");
    }
    // Acknowledging the SPU clears its flag; IRQ9 needs its own.
    spu_control(&mut b, 0x8030);
    assert_eq!(b.read(SPUSTAT, Half).map(|s| s & 0x40), Ok(0));
    assert_eq!(b.read(I_STAT, Half), Ok(1 << 9 | 1 << 3));
}

#[test]
fn dma4_refuses_what_the_spu_model_cannot_serve() {
    let mut b = Ps1Bus::new().unwrap();
    b.write(DPCR, Word, 0x0765_4321 | 8 << 16).unwrap();
    // A read under the BIOS SPU_DELAY, and a linked list, are refused
    // rather than given invented data.
    b.write(0x1f80_1014, Word, 0x2009_31e1).unwrap();
    spu_control(&mut b, 0x8030);
    b.write(DMA4 + 4, Word, 0x0001_0010).unwrap();
    b.write(DMA4 + 8, Word, 0x0100_0200).unwrap();
    run_spu(&mut b, 24 * 32);
    assert_eq!(b.step_dma(), Err(Unsupported));
    let mut b = Ps1Bus::new().unwrap();
    b.write(DPCR, Word, 0x0765_4321 | 8 << 16).unwrap();
    spu_control(&mut b, 0x8020);
    b.write(DMA4 + 8, Word, 0x0100_0401).unwrap();
    assert_eq!(b.step_dma(), Err(Unsupported));
    // Changing the RAM size while a transfer mode is selected is refused.
    assert_eq!(b.write(SPU_RAM_CONTROL, Half, 2), Err(Unsupported));
}

const CD_INDEX: u32 = 0x1f80_1800;

#[test]
fn the_cd_controller_takes_bytes_and_raises_irq2_on_its_interrupt_edge() {
    use crate::devices::cdrom::ACK_STOPPED;
    let mut b = Ps1Bus::new().unwrap();
    assert_eq!(b.read(CD_INDEX, Byte), Ok(0x18));
    assert_eq!(b.read(0xbf80_1800, Byte), Ok(0x18));
    for width in [Half, Word] {
        assert_eq!(b.read(CD_INDEX, width), Err(Unsupported));
        assert_eq!(b.write(CD_INDEX, width, 0), Err(Unsupported));
    }
    b.write(CD_INDEX, Byte, 1).unwrap();
    b.write(CD_INDEX + 2, Byte, 0x1f).unwrap();
    b.write(CD_INDEX, Byte, 0).unwrap();
    b.write(CD_INDEX + 2, Byte, 0x20).unwrap();
    b.write(CD_INDEX + 1, Byte, 0x19).unwrap();
    assert_eq!(b.read(CD_INDEX, Byte), Ok(0x90));
    b.io.advance_cdrom(ACK_STOPPED - 1).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(0));
    b.io.advance_cdrom(1).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(1 << 2));
    let version: Vec<u32> = (0..4)
        .map(|_| b.read(CD_INDEX + 1, Byte).unwrap())
        .collect();
    assert_eq!(version, [0x97, 0x01, 0x10, 0xc2]);
    // The CPU acknowledges I_STAT and the controller separately.
    b.write(I_STAT, Half, 0).unwrap();
    b.write(CD_INDEX, Byte, 1).unwrap();
    assert_eq!(b.read(CD_INDEX + 3, Byte), Ok(0xe3));
    b.write(CD_INDEX + 3, Byte, 0x1f).unwrap();
    assert_eq!(b.read(CD_INDEX + 3, Byte), Ok(0xe0));
    assert_eq!(b.read(I_STAT, Half), Ok(0));
    // An undocumented empty-tray command halts with the access recorded;
    // a refused data read is recorded too.
    b.write(CD_INDEX, Byte, 0).unwrap();
    b.write(CD_INDEX + 1, Byte, 0x1e).unwrap();
    assert_eq!(b.io.advance_cdrom(ACK_STOPPED), Err(Unsupported));
    assert_eq!(b.read(CD_INDEX + 2, Byte), Err(Unsupported));
    assert_eq!(
        b.take_refused(),
        Some(Access::Read {
            addr: CD_INDEX + 2,
            bytes: 1
        })
    );
    b.reset();
    assert_eq!(b.read(CD_INDEX, Byte), Ok(0x18));
}

#[test]
fn sio0_raises_irq7_when_the_pad_pulls_ack_low() {
    use crate::devices::sio::ACK_DELAY;
    const SIO0: u32 = 0x1f80_1040;
    let mut b = Ps1Bus::new().unwrap();
    assert_eq!(b.read(SIO0 + 4, Word), Ok(0b101));
    assert_eq!(b.read(0xbf80_1044, Half), Ok(0b101));
    b.write(SIO0 + 8, Half, 0x0d).unwrap();
    b.write(SIO0 + 14, Half, 0x88).unwrap();
    b.write(SIO0 + 10, Half, 0x1003).unwrap();
    b.write(SIO0, Byte, 0x01).unwrap();
    b.io.advance_sio(0x88 * 8 + ACK_DELAY - 1).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(0));
    b.io.advance_sio(1).unwrap();
    assert_eq!(b.read(I_STAT, Half), Ok(1 << 7));
    assert_eq!(b.read(SIO0 + 4, Word), Ok(0x287));
    assert_eq!(b.read(SIO0, Byte), Ok(0xff));
    // The port and I_STAT are acknowledged separately.
    b.write(I_STAT, Half, 0).unwrap();
    b.io.advance_sio(100).unwrap();
    b.write(SIO0 + 10, Half, 0x1013).unwrap();
    assert_eq!(b.read(SIO0 + 4, Word), Ok(0b101));
    assert_eq!(b.read(I_STAT, Half), Ok(0));
    // The unused FIFO stages hold copies of the last received byte.
    b.read_discarded(SIO0, Byte).unwrap();
    for _ in 0..6 {
        assert_eq!(b.read(SIO0, Byte), Ok(0xff));
    }
    assert_eq!(b.read(SIO0, Byte), Ok(0));
    b.reset();
    assert_eq!(b.read(SIO0 + 10, Half), Ok(0));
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
        assert_eq!(b.finish_gpu(), 0);
    }
    b.write(GP0, Word, xy(124, 380)).unwrap();
    b.finish_gpu();
    assert_eq!(b.gpu.take_drawn(), 24);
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
        b.finish_gpu();
        assert_eq!(b.gpu.take_drawn(), 16);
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
        b.finish_gpu();
        assert_eq!(b.gpu.take_drawn(), covered);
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
    bus.io.timing.advance(at_line(16));
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 0);
    bus.write(GP1, Word, 0x0500_0400).unwrap();
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 1);
    bus.io.timing.advance(at_line(17) - at_line(16));
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 0);
    bus.write(GP1, Word, 0x0500_0000).unwrap();
    assert_eq!(bus.read(GP1, Word).unwrap() >> 31, 1);
    bus.io.timing.advance(at_line(257) - at_line(17));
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
    assert_eq!(bus.finish_gpu(), 0);
    bus.write(GP1, Word, 0x0300_0000).unwrap();
    let mut frame = vec![u32::MAX; PIXELS];
    bus.gpu
        .scanout_reset(frame.as_mut_slice().try_into().unwrap());
    assert!(frame.iter().all(|&p| p == 0));
}

#[test]
fn memory_control_holds_the_bios_values_and_refuses_what_it_cannot_model() {
    let mut bus = Ps1Bus::new().unwrap();
    // A direct boot starts with the values the BIOS leaves.
    let expected = [
        0x1f00_0000,
        0x1f80_2000,
        0x0013_243f,
        0x0000_3022,
        0x0013_243f,
        0x2009_31e1,
        0x0002_0843,
        0x0007_0777,
        0x0003_1125,
    ];
    for (i, value) in expected.into_iter().enumerate() {
        assert_eq!(bus.read(0x1f80_1000 + 4 * i as u32, Word), Ok(value));
    }
    assert_eq!(bus.read(0x1f80_1060, Word), Ok(0xb88));
    assert_eq!(bus.read(0xfffe_0130, Word), Ok(0x0001_e988));
    // Delay registers keep their bits except 21-23 and the error flag.
    assert_eq!(bus.write(0x1f80_1010, Word, u32::MAX), Ok(()));
    assert_eq!(bus.read(0x1f80_1010, Word), Ok(0xef1f_ffff));
    assert_eq!(bus.write(0x1f80_1020, Word, u32::MAX), Ok(()));
    assert_eq!(bus.read(0x1f80_1020, Word), Ok(0xffff));
    // The bases may only be rewritten with their usual values.
    assert_eq!(bus.write(0x1f80_1000, Word, 0x1f00_0000), Ok(()));
    assert_eq!(bus.write(0x1f80_1004, Word, 0x1f80_2000), Ok(()));
    assert_eq!(bus.write(0x1f80_1000, Word, 0x1f48_0000), Err(Unsupported));
    assert_eq!(
        bus.take_refused(),
        Some(Access::Write {
            addr: 0x1f80_1000,
            bytes: 4,
            value: 0x1f48_0000,
        })
    );
    assert_eq!(bus.read(0x1f80_1008, Half), Err(Unsupported));

    // 0x888 selects a 2 MiB bank: the mirrors above it fault.
    bus.write(0x10_0000, Word, 0x1234_5678).unwrap();
    assert_eq!(bus.read(0x70_0000, Word), Ok(0x1234_5678));
    assert_eq!(bus.write(0x1f80_1060, Word, 0x888), Ok(()));
    assert!(bus.ram_word_mut(0x20_0000).is_none());
    assert_eq!(bus.read(0x1f_fffc, Word), Ok(0));
    assert_eq!(bus.read(0x20_0000, Word), Err(Unmapped));
    assert_eq!(bus.fetch32(0x8070_0000), Err(Unmapped));
    // 4 MiB repeats RAM twice; a 1 MiB bank or a /RAS1 bank is refused.
    assert_eq!(bus.write(0x1f80_1060, Word, 0x288), Ok(()));
    assert_eq!(bus.read(0x30_0000, Word), Ok(0x1234_5678));
    assert_eq!(bus.read(0x40_0000, Word), Err(Unmapped));
    for value in [0x088, 0xf88] {
        assert_eq!(bus.write(0x1f80_1060, Word, value), Err(Unsupported));
    }
    assert_eq!(bus.read(0x1f80_1060, Word), Ok(0x288));

    // Expansion 1 has nothing attached; the POST port takes bytes.
    for (addr, width, value) in [
        (0x1f00_0084, Word, u32::MAX),
        (0xbf07_ffff, Byte, 0xff),
        (0x9f00_0080, Half, 0xffff),
    ] {
        assert_eq!(bus.read(addr, width), Ok(value));
    }
    assert_eq!(bus.fetch32(0x1f00_0100), Err(Unsupported));
    assert_eq!(bus.write(0x1f00_0000, Byte, 0), Err(Unsupported));
    assert_eq!(bus.read(0x1f08_0000, Word), Err(Unsupported));
    assert_eq!(bus.write(0xbf80_2041, Byte, 0x0e), Ok(()));
    assert_eq!(bus.post(), 0x0e);
    assert_eq!(bus.write(0xbf80_2080, Byte, 10), Err(Unmapped));
    assert_eq!(bus.write(0x1f80_101c, Word, 0x0008_0777), Ok(()));
    assert_eq!(bus.write(0xbf80_2080, Byte, 10), Ok(()));
    assert_eq!(bus.read(0x9f80_2080, Byte), Ok(0xff));
    assert_eq!(bus.read(0x1f80_2100, Byte), Err(Unmapped));
    assert_eq!(bus.post(), 0x0e);
    assert_eq!(bus.read(0x1f80_2041, Byte), Err(Unsupported));
    // Reads outside the POST latch see an empty bus at both bus widths.
    assert_eq!(bus.read(0x1f80_2080, Word), Ok(u32::MAX));
    assert_eq!(bus.read(0xbf80_2082, Half), Ok(0xffff));
    assert_eq!(bus.read(0x1f80_2040, Word), Err(Unsupported));
    assert_eq!(bus.read(0x1f80_2040, Half), Err(Unsupported));
    assert_eq!(bus.write(0x1f80_2080, Word, 0), Ok(()));
    assert_eq!(bus.write(0x1f80_101c, Word, 0x0008_1777), Ok(()));
    assert_eq!(bus.read(0x1f80_2080, Word), Ok(u32::MAX));
    assert_eq!(bus.write(0x1f80_2084, Word, 0x1234_5678), Ok(()));
    assert_eq!(bus.read(0x1f80_2084, Word), Ok(u32::MAX));
    assert_eq!(bus.read(0x1f80_2080, Byte), Ok(0xff));
}

#[test]
fn firmware_maps_its_rom_and_starts_with_the_scratchpad_off() {
    let mut bus = Ps1Bus::new().unwrap();
    let mut rom = vec![0u8; crate::ps1::BIOS_SIZE];
    rom[..4].copy_from_slice(&0x3c08_0013u32.to_le_bytes());
    rom[crate::ps1::BIOS_SIZE - 2..].copy_from_slice(&[0xbe, 0xef]);
    bus.install_bios(rom.into_boxed_slice(), false);
    for addr in [0x1fc0_0000, 0x9fc0_0000, 0xbfc0_0000] {
        assert_eq!(bus.fetch32(addr), Ok(0x3c08_0013));
        assert_eq!(bus.read(addr + 1, Byte), Ok(0x00));
    }
    assert_eq!(bus.read(0xbfc7_fffe, Half), Ok(0xefbe));
    assert_eq!(bus.write(0xbfc0_0000, Word, 0), Err(Unsupported));
    // Past the 512 KiB the BIOS delay register selects, the bus faults.
    assert_eq!(bus.read(0xbfc8_0000, Word), Err(Unmapped));
    // The kernel installs the call vectors itself.
    assert_eq!(bus.fetch32(0xa0), Ok(0));

    assert_eq!(bus.read(0xfffe_0130, Word), Ok(0));
    assert_eq!(bus.read(0x1f80_0000, Word), Err(Unsupported));
    assert_eq!(bus.isolated_store(0), Err(Unsupported));
    // The BIOS flushes the code cache with stores while it is isolated:
    // they never reach RAM.
    assert_eq!(bus.write(0xfffe_0130, Word, 0x804), Ok(()));
    assert_eq!(bus.isolated_store(0x10), Ok(()));
    assert_eq!(bus.write(0xfffe_0130, Word, u32::MAX), Ok(()));
    assert_eq!(bus.read(0xfffe_0130, Word), Ok(!0x440));
    assert_eq!(bus.write(0xfffe_0130, Word, 0x0001_e988), Ok(()));
    assert_eq!(bus.write(0x1f80_0000, Word, 7), Ok(()));
    assert_eq!(bus.read(0x1f80_0000, Word), Ok(7));
    assert_eq!(bus.read(0x10, Word), Ok(0));
    bus.reset();
    assert_eq!(bus.read(0xfffe_0130, Word), Ok(0));
    assert_eq!(bus.fetch32(0xbfc0_0000), Ok(0x3c08_0013));
}

#[test]
fn ps2_compatibility_io_matches_the_ps1_bus_and_dma_memory_writes() {
    use crate::devices::cdrom::ACK_STOPPED;
    use crate::ps2::Ps1ModeIo;
    let mut ps1 = Ps1Bus::new().unwrap();
    const I_MASK: u32 = 0x1f80_1074;
    let mut iop = Ps1ModeIo::power_on(crate::ps2::Tray::Open).unwrap();
    let mut graphics = Gpu::new().unwrap();
    let mut ram = vec![0; RAM_SIZE];

    // Enable CD and DMA interrupts, issue Getstat, set the SIO baud rate,
    // set an SPU voice register, then have OTC write three linked RAM entries.
    for (addr, width, value) in [
        (I_MASK, Half, 0x0c),
        (CD_INDEX, Byte, 1),
        (CD_INDEX + 2, Byte, 0x1f),
        (CD_INDEX, Byte, 0),
        (CD_INDEX + 1, Byte, 1),
        (0x1f80_104e, Half, 0x88),
        (0x1f80_1c04, Half, 0x345),
        (0x1f80_1128, Half, 0x44),
        (0x1f80_10f0, Word, 0x0f65_4321),
        (DICR, Word, 0x00c0_0000),
        (0x1f80_10e0, Word, 0x108),
        (0x1f80_10e4, Word, 3),
        (0x1f80_10e8, Word, 0x1100_0002),
    ] {
        ps1.write(addr, width, value).unwrap();
        iop.write(addr, width, value).unwrap();
    }
    for _ in 0..3 {
        assert_eq!(ps1.step_dma(), Ok(Some(1)));
        assert_eq!(
            iop.step_dma(&mut ram, &mut graphics, false, 1)
                .unwrap()
                .map(|s| s.ticks),
            Some(1)
        );
    }
    assert_eq!(&ram[0x100..0x10c], &ps1.ram()[0x100..0x10c]);
    assert_eq!(&ram[0x100..0x104], &0x00ff_ffffu32.to_le_bytes());
    ps1.io.advance(ACK_STOPPED).unwrap();
    iop.advance(ACK_STOPPED).unwrap();
    for (addr, width, value) in [
        (I_STAT, Half, 0x0c),
        (CD_INDEX + 1, Byte, 0x10),
        (0x1f80_104e, Half, 0x88),
        (0x1f80_1c04, Half, 0x345),
        (0x1f80_1128, Half, 0x44),
    ] {
        assert_eq!(ps1.read(addr, width), Ok(value));
        assert_eq!(iop.read(addr, width), Ok(value));
    }
    // Native SIO2 and misaligned accesses are outside the compatibility bank.
    for addr in [0x1f80_8268, I_MASK + 1] {
        assert_eq!(iop.read(addr, Half), Err(Unsupported));
    }
}

#[test]
fn event_bounded_periods_preserve_load_and_branch_delays() {
    use cpu_r3000a::{Cpu, Step};
    use emu_common::state::{State, Stream};

    // The load in the branch delay slot remains pending on the next iteration.
    // The second loop changes a register on every trip; the third writes RAM.
    for (first, delay) in [
        (0x0060_2021, 0x8c43_0000), // addu r4,r3,zero / lw r3,0(r2)
        (0x2463_0001, 0x0000_0000), // addiu r3,r3,1 / nop
        (0xac43_0000, 0x2463_0001), // sw r3,0(r2) / addiu r3,r3,1
    ] {
        let make_bus = || {
            let mut bus = Ps1Bus::new().unwrap();
            for (at, word) in [
                (0, first),
                (4, 0x1000_fffe),
                (8, delay),
                (0x400, 0x1234_5678),
            ] {
                bus.write(at, Word, word).unwrap();
            }
            bus
        };
        let (mut actual, mut reference) = (Cpu::new(0), Cpu::new(0));
        let (mut bus, mut reference_bus) = (make_bus(), make_bus());
        for cpu in [&mut actual, &mut reference] {
            cpu.set_reg(2, 0x400);
        }
        let mut port = crate::devices::gte::GtePort::default();
        for count in [1, 52, 373, 48, 49, 50] {
            let mut budget = 0;
            for _ in 0..count {
                let (step, wait) =
                    reference.step_after_plain_timed(&mut reference_bus, &mut port, None);
                assert_eq!(step, Step::Retired);
                budget += 1 + wait;
            }
            assert_eq!(actual.run_plain(&mut bus, budget), budget);
            let saved = |cpu: &mut Cpu| {
                let mut state = [0; 256];
                cpu.state(&mut Stream::Write(&mut state)).unwrap();
                state
            };
            assert_eq!(saved(&mut actual), saved(&mut reference));
            assert_eq!(bus.read(0x400, Word), reference_bus.read(0x400, Word));
        }
    }
}

#[test]
fn counted_ram_loop_with_status_poll_matches_single_steps() {
    use cpu_r3000a::{Cpu, Step};
    use emu_common::state::{State, Stream};

    for status in [
        0x1f80_10a8, // DMA2 CHCR
        0x1f80_10f4, // DICR
        0x1f80_1824, // MDEC
        #[cfg(feature = "geometry-timing")]
        GP1,
    ] {
        let mut states = [[0; 256]; 2];
        for (pass, saved) in states.iter_mut().enumerate() {
            let mut bus = Ps1Bus::new().unwrap();
            #[cfg(feature = "geometry-timing")]
            if status == GP1 {
                let start = bus.io.timing.ticks_to_edge();
                bus.io.timing.advance(start);
                bus.read(GP1, Word).unwrap();
            }
            assert_eq!(
                bus.stable_load(status, Word),
                Some(bus.read(status, Word).unwrap())
            );
            let program = [
                0x8c27_0000,
                0, // lw r7,0(r1) / nop
                0x8c48_0000,
                0,           // lw r8,0(r2) / nop
                0x3108_0000, // andi r8,r8,0
                0x24e7_0001, // addiu r7,r7,1
                0xac27_0000, // sw r7,0(r1)
                0x2407_0000, // addiu r7,zero,0
                0x1000_fff7,
                0, // branch to first load / nop
            ];
            for (i, word) in program.iter().enumerate() {
                bus.write(4 * i as u32, Word, *word).unwrap();
            }
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 0x400);
            cpu.set_reg(2, status);
            let budget = 32 * (program.len() as u32 + bus.load_wait(0x400) + bus.load_wait(status));
            if pass == 0 {
                assert_eq!(cpu.run_plain(&mut bus, budget), budget);
            } else {
                let mut port = crate::devices::gte::GtePort::default();
                let mut elapsed = 0;
                for _ in 0..32 * program.len() {
                    let (step, wait) = cpu.step_after_plain_timed(&mut bus, &mut port, None);
                    assert_eq!(step, Step::Retired);
                    elapsed += 1 + wait;
                }
                assert_eq!(elapsed, budget);
            }
            assert_eq!(bus.read(0x400, Word), Ok(32));
            cpu.state(&mut Stream::Write(saved)).unwrap();
        }
        assert_eq!(states[0], states[1]);
    }
}

#[test]
fn batched_memory_matches_scalar_byte_half_and_unaligned_transfers() {
    use cpu_r3000a::{Cpu, Step};
    use emu_common::state::{State, Stream};
    let mut batched = Ps1Bus::new().unwrap();
    let mut scalar = Ps1Bus::new().unwrap();
    for base in [0x8000_0400, 0xa000_0400, SCRATCH_BASE] {
        for op in [
            0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x28, 0x29, 0x2a, 0x2b, 0x2e,
        ] {
            for lane in 0..4 {
                let align = match op {
                    0x21 | 0x25 | 0x29 => 1,
                    0x23 | 0x2b => 3,
                    _ => 0,
                };
                if lane & align != 0 {
                    continue;
                }
                let mut states = [[0; 256]; 2];
                for (index, bus) in [&mut batched, &mut scalar].into_iter().enumerate() {
                    let load = 0x8c43_0000; // lw r3,0(r2)
                    let access = (op << 26) | (2 << 21) | (3 << 16) | lane;
                    for (at, word) in [(0, load), (4, access), (8, 0), (base, 0x9182_f4c5)] {
                        bus.write(at, Word, word).unwrap();
                    }
                    let mut cpu = Cpu::new(0);
                    cpu.set_reg(2, base);
                    cpu.set_reg(3, 0x7132_8536);
                    if index == 0 {
                        let wait = if base == SCRATCH_BASE { 0 } else { 5 };
                        let ticks = 3 + wait * (1 + u32::from(op < 0x28));
                        assert_eq!(cpu.run_plain(bus, ticks), ticks);
                    } else {
                        for _ in 0..3 {
                            assert_eq!(cpu.step(bus), Step::Retired);
                        }
                    }
                    cpu.state(&mut Stream::Write(&mut states[index])).unwrap();
                }
                assert_eq!(states[0], states[1], "op {op:x} lane {lane}");
                assert_eq!(batched.read(base, Word), scalar.read(base, Word));
            }
        }
    }
}

#[test]
fn counted_poll_rechecks_dma_writes_at_the_next_device_budget() {
    use cpu_r3000a::{Cpu, Step};
    use emu_common::state::{State, Stream};

    // Increment through a RAM mirror, then poll a different word. DMA6
    // terminates an ordering table at the polled word between CPU budgets.
    let machine = || {
        let mut bus = Ps1Bus::new().unwrap();
        for (i, word) in [
            0x8c3f_0000,
            0,           // lw r31,0(r1)
            0x27ff_0001, // addiu r31,r31,1
            0xac5f_0000, // sw r31,0(r2)
            0x27e0_0000, // addiu zero,r31,0
            0x8c3f_0004,
            0, // lw r31,4(r1)
            0x13e0_fff8,
            0, // beq r31,zero,loop
            0x1000_ffff,
            0, // spin at exit
        ]
        .into_iter()
        .enumerate()
        {
            bus.write(i as u32 * 4, Word, word).unwrap();
        }
        let mut cpu = Cpu::new(0);
        cpu.set_reg(1, 0x8000_0100);
        cpu.set_reg(2, 0xa020_0100);
        (cpu, bus)
    };
    let (mut fast, mut bus) = machine();
    let (mut scalar, mut reference) = machine();
    let mut port = crate::devices::gte::GtePort::default();
    for count in [288, 1, 300] {
        let mut budget = 0;
        for _ in 0..count {
            let (step, wait) = scalar.step_after_plain_timed(&mut reference, &mut port, None);
            assert_eq!(step, Step::Retired);
            budget += 1 + wait;
        }
        if count == 288 {
            assert_eq!(budget, 32 * (9 + 2 * 5));
        }
        assert_eq!(fast.run_plain(&mut bus, budget), budget);
        let saved = |cpu: &mut Cpu| {
            let mut state = [0; 256];
            cpu.state(&mut Stream::Write(&mut state)).unwrap();
            state
        };
        assert_eq!(saved(&mut fast), saved(&mut scalar));
        assert_eq!(bus.ram(), reference.ram());
        if count == 288 {
            assert_eq!(bus.read(0x100, Word), Ok(32));
            for b in [&mut bus, &mut reference] {
                for (addr, value) in [
                    (0x1f80_10f0, 0x0f65_4321),
                    (0x1f80_10e0, 0x104),
                    (0x1f80_10e4, 1),
                    (0x1f80_10e8, 0x1100_0002),
                ] {
                    b.write(addr, Word, value).unwrap();
                }
                assert_eq!(b.step_dma(), Ok(Some(1)));
            }
        }
    }
    assert_eq!(bus.read(0x100, Word), Ok(33));
    assert_eq!(fast.reg(31), 0x00ff_ffff);
}

#[test]
fn data_timing_depends_on_the_physical_target_and_successful_access() {
    use cpu_r3000a::{Cpu, Step};
    let mut bus = Ps1Bus::new().unwrap();
    let mut port = crate::devices::gte::GtePort::default();
    for address in [0x400, 0x8020_0400, 0xa060_0400, SCRATCH_BASE, 0x1f80_1100] {
        let wait = if matches!(address, SCRATCH_BASE | 0x1f80_1100) {
            0
        } else {
            5
        };
        for reg in [0, 1, 2] {
            let word = 0x8c40_0000 | reg << 16;
            bus.write(0, Word, word).unwrap();
            let mut cpu = Cpu::new(0);
            cpu.set_reg(2, address);
            if wait != 0 {
                assert_eq!(cpu.run_plain_until_scalar(&mut bus, 5), (0, Some(word)));
                assert_eq!(cpu.pc(), 0);
            }
            assert_eq!(
                cpu.step_after_plain_timed(&mut bus, &mut port, None),
                (Step::Retired, wait)
            );
        }
    }
    bus.write(0, Word, 0x8c00_0401).unwrap();
    assert_eq!(
        Cpu::new(0).step_after_plain_timed(&mut bus, &mut port, None),
        (Step::Exception(4), 0)
    );
}

#[test]
fn register_projections_check_width_alias_and_observation_time() {
    let mut bus = Ps1Bus::new().unwrap();
    bus.write(0x1f80_1074, Half, 0x3ff).unwrap();
    bus.write(0x1f80_1128, Word, 0xfffe).unwrap();
    bus.io.timing.advance(13);
    for segment in [0, 0x8000_0000, 0xa000_0000] {
        let io = segment | 0x1f80_0000;
        for width in [Word, Half] {
            assert_eq!(bus.stable_load(io + 0x1074, width), Some(0x3ff));
            assert_eq!(bus.stable_load(io + 0x1128, width), Some(0xfffe));
            assert_eq!(bus.stable_load(io + 0x1120, width), None);
            assert_eq!(bus.timed_load(io + 0x1120, width, 6), Some(19));
            assert_eq!(bus.timed_load(io + 0x1124, width, 6), None);
            assert_eq!(bus.timed_load(io + 0x1122, width, 6), None);
        }
        assert_eq!(bus.timed_load(io + 0x1120, Byte, 1), None);
        assert_eq!(bus.timed_load(io + 0x1074, Byte, 1), None);
    }
    assert_eq!(bus.timed_load(0xdf80_1120, Word, 6), None);
    assert_eq!(bus.read(0x1f80_1120, Word), Ok(13));
}
