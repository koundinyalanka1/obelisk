use crate::devices::dma::Service;
use crate::ps1::bus::Ps1Bus;
use cpu_r3000a::{Bus, BusFault, Width};

const GPU: u32 = 0x1f80_10a0;
const OTC: u32 = 0x1f80_10e0;
const DPCR: u32 = 0x1f80_10f0;
const DICR: u32 = 0x1f80_10f4;
const GPU_PORT: u32 = 0x1f80_1810;
const GP1: u32 = GPU_PORT + 4;
const STAT: u32 = 0x1f80_1070;

fn write(b: &mut Ps1Bus, addr: u32, value: u32) {
    b.write(addr, Width::Word, value).unwrap();
}

fn read(b: &mut Ps1Bus, addr: u32) -> u32 {
    b.read(addr, Width::Word).unwrap()
}

fn arm(b: &mut Ps1Bus, base: u32, addr: u32, count: u32, control: u32) {
    for (offset, value) in [(0, addr), (4, count), (8, control)] {
        write(b, base + offset, value);
    }
}

fn gp0(b: &mut Ps1Bus, words: &[u32]) {
    for &word in words {
        write(b, GPU_PORT, word);
    }
}

fn run(b: &mut Ps1Bus, base: u32, limit: u32) -> u32 {
    let mut ticks = 0;
    for _ in 0..limit {
        if read(b, base + 8) & (1 << 24) == 0 {
            return ticks;
        }
        let elapsed = b.step_dma().unwrap().unwrap_or(1);
        b.io.advance(elapsed).unwrap();
        ticks += elapsed;
    }
    panic!("DMA at {base:#x} did not finish in {limit} steps");
}

#[test]
fn a_revisited_instruction_observes_gpu_dma_and_aliased_cpu_writes() {
    use cpu_r3000a::Cpu;
    let mut b = Ps1Bus::new().unwrap();
    let mut cpu = Cpu::new(0x8000_0400);
    write(&mut b, 0x400, 0x2402_0001); // addiu r2,zero,1
    write(&mut b, 0x404, 0x0800_0100); // j 0x80000400
    write(&mut b, 0x408, 0);
    let lap = |cpu: &mut Cpu, b: &mut Ps1Bus| {
        assert_eq!(cpu.run_plain_until_scalar(b, 3), (3, None));
        assert_eq!(cpu.pc(), 0x8000_0400);
    };
    lap(&mut cpu, &mut b);
    assert_eq!(cpu.reg(2), 1);

    // A VRAM download replaces the first instruction without a CPU store.
    let replacement = 0x3443_002a; // ori r3,r2,42
    gp0(&mut b, &[0xa000_0000, 0, 0x0001_0002, replacement]);
    gp0(&mut b, &[0xc000_0000, 0, 0x0001_0002]);
    write(&mut b, GP1, 0x0400_0003);
    write(&mut b, DPCR, 1 << 11);
    arm(&mut b, GPU, 0x400, 1, 0x0100_0000);
    assert_eq!(run(&mut b, GPU, 2), 1);
    assert_eq!(read(&mut b, 0x400), replacement);
    lap(&mut cpu, &mut b);
    assert_eq!(cpu.reg(3), 43);

    write(&mut b, 0xa060_0400, 0x0062_2023); // subu r4,r3,r2
    lap(&mut cpu, &mut b);
    assert_eq!(cpu.reg(4), 42);
}

#[test]
fn otc_waits_for_both_start_bits_and_dpcr_and_writes_only_the_table() {
    let mut b = Ps1Bus::new().unwrap();
    b.ram_mut()[0x101c..0x1034].fill(0xa5);
    arm(&mut b, OTC, 0x8060_102f, 0x1234_0004, 0x5100_0703);
    assert_eq!(b.step_dma(), Ok(None));
    write(&mut b, OTC + 8, 0x1000_0000);
    write(&mut b, DPCR, 1 << 27);
    assert_eq!(b.step_dma(), Ok(None));
    write(&mut b, OTC + 8, 0x0100_0002);
    assert_eq!(b.step_dma(), Ok(None));
    assert_eq!(read(&mut b, 0x102c), 0xa5a5_a5a5);
    write(&mut b, OTC + 8, 0x5100_0703);
    assert_eq!(run(&mut b, OTC, 5), 4);
    assert_eq!(read(&mut b, OTC), 0x0060_102f);
    assert_eq!(read(&mut b, OTC + 4), 0x1234_0004);
    assert_eq!(read(&mut b, OTC + 8), 0x4000_0002);
    let expected = [
        0xa5a5_a5a5,
        0xff_ffff,
        0x60_1020,
        0x60_1024,
        0x60_1028,
        0xa5a5_a5a5,
    ];
    for (i, word) in expected.into_iter().enumerate() {
        assert_eq!(read(&mut b, 0x101c + 4 * i as u32), word);
    }
}

#[test]
fn zero_counts_are_65536_and_large_slice_transfers_are_resumable() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x0800_0800);
    arm(&mut b, OTC, 0x13_fffc, 0xbeef_0000, 0x1100_0002);
    assert_eq!(run(&mut b, OTC, 65_537), 65_536);
    assert_eq!(read(&mut b, 0x13_fffc), 0x13_fff8);
    assert_eq!(read(&mut b, 0x10_0004), 0x10_0000);
    assert_eq!(read(&mut b, 0x10_0000), 0xff_ffff);
    assert_eq!(read(&mut b, 0x0f_fffc), 0);
    write(&mut b, GP1, 0x0400_0002);
    arm(&mut b, GPU, 0, 0, 0x0100_0201);
    for _ in 0..65_536 {
        assert_eq!(b.step_dma(), Ok(Some(1)));
    }
    assert_eq!(read(&mut b, GPU), 0x40000);
    assert_eq!(read(&mut b, GPU + 4), 0xffff_0000);
    assert_eq!(read(&mut b, GPU + 8), 0x0100_0201);
    write(&mut b, GPU + 8, 0);
    assert_eq!(b.step_dma(), Ok(None));
    assert_eq!(read(&mut b, DICR), 0);
}

#[test]
fn burst_can_wait_for_dreq_or_force_start_and_leaves_fill_work_to_the_gpu() {
    let mut b = Ps1Bus::new().unwrap();
    for (addr, value) in [(0x104, 0x02ff_0000), (0x100, 0), (0xfc, 0x0001_0010)] {
        write(&mut b, addr, value);
    }
    write(&mut b, DPCR, 0x800);
    arm(&mut b, GPU, 0x105, 0x2222_0003, 0x0100_0003);
    assert_eq!(b.step_dma(), Ok(None));
    write(&mut b, GP1, 0x0400_0002);
    assert_eq!(run(&mut b, GPU, 4), 3);
    // A 16x1 fill: 4.8 plus 1.016 ticks.
    assert_eq!(b.finish_gpu(), 6);
    assert_eq!(read(&mut b, GPU), 0x105);
    assert_eq!(read(&mut b, GPU + 4), 0x2222_0003);
    assert_eq!(read(&mut b, GPU + 8), 3);
    write(&mut b, GP1, 0x0400_0000);
    gp0(&mut b, &[0xc000_0000, 0, 0x0001_0002]);
    assert_eq!(read(&mut b, GPU_PORT), 0x7c00_7c00);
    arm(&mut b, GPU, 0x400, 1, 0x1100_0001);
    assert_eq!(run(&mut b, GPU, 2), 1);
    assert_eq!(read(&mut b, GPU + 8), 1);
}

#[test]
fn slices_release_the_cpu_can_be_stopped_and_latch_flags_without_master() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x800);
    write(&mut b, DICR, 0x0004_0000);
    arm(&mut b, GPU, 0x1f_fffe, 0x0003_0001, 0x0100_0201);
    assert_eq!(b.step_dma(), Ok(None));
    assert!(b.io.idle_budget() > 1);
    write(&mut b, GP1, 0x0400_0002);
    assert_eq!(b.step_dma(), Ok(Some(1)));
    assert_eq!(read(&mut b, GPU), 0x20_0000);
    assert_eq!(read(&mut b, GPU + 4), 0x0002_0001);
    assert_eq!(b.step_dma(), Ok(None));
    write(&mut b, GPU + 8, 0x201);
    assert_eq!(b.step_dma(), Ok(None));
    assert_eq!(read(&mut b, DICR), 0x0004_0000);
    write(&mut b, GPU + 8, 0x0100_0201);
    run(&mut b, GPU, 4);
    assert_eq!(read(&mut b, GPU), 0x20_0008);
    assert_eq!(read(&mut b, GPU + 4), 1);
    assert_eq!(read(&mut b, DICR), 0x0404_0000);
    assert_eq!(read(&mut b, STAT), 0);
    write(&mut b, DICR, 0x0080_0000);
    assert_eq!(read(&mut b, DICR), 0x8480_0000);
    assert_eq!(read(&mut b, STAT), 8);
    assert!(!b.io.timing.irq_level());
    write(&mut b, STAT + 4, 8);
    assert!(b.io.timing.irq_level());
    b.write_masked32(DICR, u32::MAX, 8).unwrap();
    assert_eq!(read(&mut b, DICR), 0x0080_0000);
    assert!(b.io.timing.irq_level());
    write(&mut b, STAT, !8);
    assert!(!b.io.timing.irq_level());
}

#[test]
fn arbitration_and_w1c_flags_distinguish_gpu_and_otc_at_one_ram_address() {
    for (gpu_priority, otc_priority, gpu_first) in [(1, 2, true), (2, 1, false), (3, 3, false)] {
        let mut b = Ps1Bus::new().unwrap();
        gp0(
            &mut b,
            &[
                0xa000_0000,
                0,
                0x0001_0002,
                0xabcd_4321,
                0xc000_0000,
                0,
                0x0001_0002,
            ],
        );
        write(&mut b, GP1, 0x0400_0003);
        arm(&mut b, GPU, 0x400, 1, 0x0100_0000);
        arm(&mut b, OTC, 0x400, 1, 0x1100_0002);
        write(&mut b, DICR, 0x00c4_0000);
        write(
            &mut b,
            DPCR,
            (8 + gpu_priority) << 8 | (8 + otc_priority) << 24,
        );
        assert_eq!(b.step_dma(), Ok(Some(1)));
        assert_eq!(
            read(&mut b, DICR),
            if gpu_first { 0x84c4_0000 } else { 0xc0c4_0000 }
        );
        assert_eq!(read(&mut b, STAT), 8);
        write(&mut b, STAT, 0);
        assert_eq!(b.step_dma(), Ok(Some(1)));
        assert_eq!(read(&mut b, STAT), 0);
        assert_eq!(read(&mut b, DICR), 0xc4c4_0000);
        assert_eq!(
            read(&mut b, 0x400),
            if gpu_first { 0xff_ffff } else { 0xabcd_4321 }
        );
        b.write(DICR + 3, Width::Byte, 4).unwrap();
        assert_eq!(read(&mut b, DICR), 0xc0c4_0000);
        write(&mut b, DICR, 0x0080_0000);
        assert_eq!(read(&mut b, DICR), 0xc080_0000);
        b.write(DICR + 3, Width::Byte, 0x40).unwrap();
        assert_eq!(read(&mut b, DICR), 0x0080_0000);
    }
}

#[test]
fn empty_node_window_excludes_competing_channels() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x0800_0800);
    write(&mut b, GP1, 0x0400_0002);
    write(&mut b, 0x100, 0x104);
    arm(&mut b, GPU, 0x100, 0, 0x0100_0401);
    assert_eq!(b.step_dma(), Ok(Some(7)));
    b.io.advance(7).unwrap();
    assert!(b.io.sole_channel_waiting());
    assert_eq!(b.io.idle_budget(), 3);
    arm(&mut b, OTC, 0x200, 1, 0x1100_0002);
    assert!(!b.io.sole_channel_waiting());
    assert_eq!(b.step_dma(), Ok(None));
    b.io.advance(1).unwrap();
    assert_eq!(b.step_dma(), Ok(Some(1)));
    assert_eq!(read(&mut b, 0x200), 0xff_ffff);
}

#[cfg(any(not(feature = "gpu-timing"), feature = "geometry-timing"))]
#[test]
fn list_polygon_groups_keep_the_third_vertex_draw_on_its_own_tick() {
    for packet in [
        &[0x2000_00ff, 0, 16, 16 << 16][..],
        &[0x2800_ff00, 0, 16, 16 << 16, 0x100010],
        &[
            0x3c00_00ff,
            0,
            0,
            0x223344,
            16,
            0,
            0xabcdef,
            16 << 16,
            0,
            0x808080,
            0x100010,
            0,
        ],
    ] {
        let n = packet.len() as u32;
        let make = || {
            let mut b = Ps1Bus::new().unwrap();
            gp0(&mut b, &[0xe407_ffff]);
            write(&mut b, DPCR, 0x800);
            write(&mut b, GP1, 0x0400_0002);
            write(&mut b, 0x100, (n << 24) | 0xff_ffff);
            for (i, &word) in packet.iter().enumerate() {
                write(&mut b, 0x104 + 4 * i as u32, word);
            }
            arm(&mut b, GPU, 0x100, 0, 0x0100_0401);
            assert_eq!(b.step_dma(), Ok(Some(9)));
            b.io.advance(9).unwrap();
            b
        };
        let (mut b, mut scalar) = (make(), make());
        transfer_words(&mut b, 32, n);
        for _ in 0..n {
            transfer_words(&mut scalar, 1, 1);
        }
        for reg in [DICR, STAT, GPU, GPU + 8, GP1] {
            assert_eq!(read(&mut b, reg), read(&mut scalar, reg));
        }
        assert_eq!(b.gpu.finish(), scalar.gpu.finish());
        let mut guarded = make();
        write(&mut guarded, DICR, 0x0084_0000);
        transfer_words(&mut guarded, 32, 1);
        transfer_words(&mut make(), n, 1);
    }
}

#[test]
fn next_empty_list_header_is_fetched_after_the_inter_node_grant() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x800);
    write(&mut b, GP1, 0x0400_0002);
    write(&mut b, 0x100, 0x104);
    write(&mut b, 0x104, 0xff_ffff);
    arm(&mut b, GPU, 0x100, 0, 0x0100_0401);

    let header_ticks = b.step_dma().unwrap().unwrap();
    b.io.advance(header_ticks).unwrap();
    for _ in header_ticks..10 {
        assert_eq!(read(&mut b, GPU), 0x104);
        assert_eq!(b.step_dma(), Ok(None));
        b.io.advance(1).unwrap();
    }
    // An edit before the second fetch must be visible to DMA.
    write(&mut b, 0x104, 0x108);
    assert!(b.step_dma().unwrap().is_some());
    assert_eq!(read(&mut b, GPU), 0x108);
    assert_ne!(read(&mut b, GPU + 8) & (1 << 24), 0);
}

#[test]
fn linked_headers_are_not_gp0_words_and_packets_can_span_an_empty_node() {
    let mut b = Ps1Bus::new().unwrap();
    for (addr, value) in [
        (0x200, 0x0100_0340),
        (0x204, 0x0200_00ff),
        (0x340, 0x0000_0180),
        (0x180, 0x02ff_ffff),
        (0x184, 0x0001_0020),
        (0x188, 0x0001_0010),
    ] {
        write(&mut b, addr, value);
    }
    write(&mut b, DPCR, 0x800);
    write(&mut b, DICR, 0x0084_0004);
    write(&mut b, GP1, 0x0400_0002);
    arm(&mut b, GPU, 0x0020_0202, 0xdead_beef, 0x0100_0401);
    b.step_dma().unwrap();
    assert_eq!(read(&mut b, STAT), 0);
    b.step_dma().unwrap();
    assert_eq!(read(&mut b, DICR), 0x8484_0004);
    assert_eq!(read(&mut b, GPU), 0x340);
    assert_eq!(read(&mut b, GPU + 8), 0x0100_0401);
    write(&mut b, DICR, 0x0484_0000);
    write(&mut b, STAT, !8);
    run(&mut b, GPU, 10);
    assert_eq!(read(&mut b, GPU), 0xff_ffff);
    assert_eq!(read(&mut b, GPU + 4), 0xdead_beef);
    assert_eq!(read(&mut b, GPU + 8), 0x401);
    assert_eq!(read(&mut b, STAT), 8);
    // The 16x1 fill completed by the last node is still drawing.
    assert_eq!(b.finish_gpu(), 6);
    gp0(&mut b, &[0xc000_0000, 0x0001_0020, 0x0001_0002]);
    assert_eq!(read(&mut b, GPU_PORT), 0x001f_001f);
}

#[test]
fn invalid_dma_addresses_raise_a_bus_error_instead_of_aliasing_ram() {
    for pointer in [0x80_0000, 0xff_fffe] {
        let mut b = Ps1Bus::new().unwrap();
        write(&mut b, 0x100, pointer);
        write(&mut b, DPCR, 0x800);
        write(&mut b, GP1, 0x0400_0002);
        arm(&mut b, GPU, 0x100, 0, 0x0100_0401);
        run(&mut b, GPU, 6);
        assert_eq!(read(&mut b, GPU), pointer);
        assert_eq!(read(&mut b, GPU + 8), 0x401);
        assert_eq!(read(&mut b, DICR), 0x8000_8000);
        assert_eq!(read(&mut b, STAT), 8);
    }
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, 0x1f_fffc, 0x2222_2222);
    write(&mut b, DPCR, 1 << 27);
    arm(&mut b, OTC, 4, 3, 0x1100_0002);
    run(&mut b, OTC, 4);
    assert_eq!(read(&mut b, 4), 0);
    assert_eq!(read(&mut b, 0), 0xff_fffc);
    assert_eq!(read(&mut b, 0x1f_fffc), 0x2222_2222);
    assert_eq!(read(&mut b, DICR), 0x8000_8000);
}

// SCPH-5501 gpustate 06SIR: GP0(1Fh) set GPUSTAT bit 24 and I_STAT bit 1.
// GP1(02h) cleared only bit 24, and repeating GP0(1Fh) before it raised no
// new I_STAT bit. https://psx.wiki/tests/gpu-state/
#[test]
fn gp0_1f_from_the_cpu_or_dma2_latches_irq1_only_on_a_rising_edge() {
    const REQUEST: u32 = 1 << 24;
    let mut b = Ps1Bus::new().unwrap();
    gp0(&mut b, &[0x1f00_0000]);
    assert_eq!(read(&mut b, GP1) & REQUEST, REQUEST);
    assert_eq!(read(&mut b, STAT), 2);
    write(&mut b, STAT, !2);
    gp0(&mut b, &[0x1f00_0000]);
    assert_eq!(read(&mut b, STAT), 0);
    write(&mut b, GP1, 0x02ff_ffff);
    assert_eq!(read(&mut b, GP1) & REQUEST, 0);
    assert_eq!(read(&mut b, STAT), 0);

    write(&mut b, 0x100, 0x1f00_0000);
    write(&mut b, DPCR, 0x800);
    arm(&mut b, GPU, 0x100, 1, 0x1100_0001);
    run(&mut b, GPU, 16);
    assert_eq!(read(&mut b, GP1) & REQUEST, REQUEST);
    assert_eq!(read(&mut b, STAT), 2);
    // A machine reset clears both the GPU flag and the latched bit.
    b.reset();
    assert_eq!(read(&mut b, GP1) & REQUEST, 0);
    assert_eq!(read(&mut b, STAT), 0);
}

#[test]
fn unsupported_gpu_modes_and_commands_do_not_report_success() {
    for control in [0x1100_0301, 0x1100_0601, 0x1100_0400, 0x1100_0001] {
        let mut b = Ps1Bus::new().unwrap();
        write(&mut b, 0x100, 0xff00_0000);
        write(&mut b, DPCR, 0x800);
        write(&mut b, DICR, 0x0084_0000);
        arm(&mut b, GPU, 0x100, 1, control);
        assert_eq!(b.step_dma(), Err(BusFault::Unsupported));
        assert_eq!(read(&mut b, DICR), 0x0084_0000);
        b.reset();
        assert_eq!(b.step_dma(), Ok(None));
    }
}

fn transfer_words(b: &mut Ps1Bus, deadline: u32, words: u32) {
    assert_eq!(
        b.step_dma_until(deadline),
        Ok(Some(Service {
            ticks: words,
            steps: words
        }))
    );
    b.io.advance(words).unwrap();
    b.advance_gpu(words).unwrap();
}

#[test]
fn otc_stops_before_deadlines_and_raises_irq_only_on_the_terminator() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 1 << 27);
    write(&mut b, DICR, 0x00c0_0000);
    arm(&mut b, OTC, 0x400, 16, 0x1100_0002);
    transfer_words(&mut b, 5, 4);
    assert_eq!(read(&mut b, 0x3f4), 0x3f0);
    assert_eq!(read(&mut b, 0x3f0), 0);
    transfer_words(&mut b, u32::MAX, 11);
    assert_eq!(read(&mut b, DICR), 0x00c0_0000);
    assert_eq!(read(&mut b, STAT) & 8, 0);
    transfer_words(&mut b, u32::MAX, 1);
    assert_eq!(read(&mut b, 0x3c4), 0xff_ffff);
    assert_eq!(read(&mut b, DICR), 0xc0c0_0000);
    assert_eq!(read(&mut b, STAT) & 8, 8);
}

#[test]
fn otc_address_wrap_fault_occurs_on_the_first_invalid_tick() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 1 << 27);
    arm(&mut b, OTC, 4, 4, 0x1100_0002);
    transfer_words(&mut b, u32::MAX, 2);
    assert_eq!(read(&mut b, 0), 0xff_fffc);
    assert_eq!(read(&mut b, DICR), 0);
    transfer_words(&mut b, u32::MAX, 1);
    assert_eq!(read(&mut b, DICR), 0x8000_8000);
    assert_eq!(read(&mut b, OTC + 8) & (1 << 24), 0);
}

#[test]
fn otc_yields_as_soon_as_a_higher_priority_chopped_channel_resumes() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x0900_0800);
    write(&mut b, GP1, 0x0400_0002);
    arm(&mut b, GPU, 0x2000, 3, 0x1121_0101);
    arm(&mut b, OTC, 0x400, 16, 0x1100_0002);
    for words in [1, 1, 3, 1] {
        transfer_words(&mut b, u32::MAX, words);
    }
    assert_eq!(read(&mut b, GPU), 0x2008);
    transfer_words(&mut b, u32::MAX, 1);
    assert_eq!(read(&mut b, GPU), 0x200c);
    assert_eq!(read(&mut b, 0x3f4), 0x3f0);
    assert_eq!(read(&mut b, 0x3f0), 0);
}

const MDEC: u32 = 0x1f80_1820;
const INPUT: u32 = 0x1f80_1080;
const OUTPUT: u32 = INPUT + 0x10;

fn interleaved_mdec_transfer() -> Ps1Bus {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x88);
    write(&mut b, DICR, 0x0083_0000);
    write(&mut b, MDEC + 4, 0x6000_0000);
    for i in 0..32 {
        write(&mut b, 0x1000 + 4 * i, 0x1010_1010);
    }
    write(&mut b, MDEC, 0x4000_0001);
    arm(&mut b, INPUT, 0x1000, 0x0001_0020, 0x0100_0201);
    run(&mut b, INPUT, 40);
    assert_eq!(read(&mut b, MDEC + 4), 0x8004_ffff);
    write(&mut b, MDEC, 0x6000_0000);
    for i in 0..32 {
        write(&mut b, MDEC, if i < 4 { 0x4000_4000 } else { 0 });
    }
    b.ram_mut()[0x2ffc..0x3204].fill(0xa5);
    arm(&mut b, OUTPUT, 0x3000, 0x0004_0020, 0x0100_0200);
    assert_eq!(b.step_dma(), Ok(None));
    for (i, value) in [0i16, 0, -64, -32, 0, 32].into_iter().enumerate() {
        write(
            &mut b,
            0x1000 + 4 * i as u32,
            0xfe00_0400 | (u32::from(value as u16) & 1023),
        );
    }
    write(&mut b, MDEC, 0x3800_0006);
    arm(&mut b, INPUT, 0x1000, 0x0001_0006, 0x0100_0201);
    b
}

#[test]
fn grouped_mdec_output_matches_single_steps_through_each_slice() {
    let mut grouped = interleaved_mdec_transfer();
    let mut scalar = interleaved_mdec_transfer();
    let mut batches = 0;
    let mut ticks = 0;
    while read(&mut grouped, OUTPUT + 8) & (1 << 24) != 0 {
        assert!(ticks < 160);
        let count = match grouped.step_dma_until(19).unwrap() {
            Some(Service { ticks, steps }) => {
                assert_eq!(steps, ticks);
                assert!(ticks < 19);
                batches += usize::from(ticks > 1);
                for _ in 0..steps {
                    assert_eq!(scalar.step_dma(), Ok(Some(1)));
                    scalar.io.advance(1).unwrap();
                }
                ticks
            }
            None => {
                assert_eq!(scalar.step_dma(), Ok(None));
                scalar.io.advance(1).unwrap();
                1
            }
        };
        ticks += count;
        grouped.io.advance(count).unwrap();
        for addr in [OUTPUT, OUTPUT + 4, OUTPUT + 8, MDEC + 4, DICR, STAT] {
            assert_eq!(read(&mut grouped, addr), read(&mut scalar, addr));
        }
        assert_eq!(
            &grouped.ram()[0x2ffc..0x3204],
            &scalar.ram()[0x2ffc..0x3204]
        );
    }
    assert!(batches >= 4);
}

#[test]
fn mdec_dma_receives_tables_and_writes_four_tiles_into_interleaved_rows() {
    let mut b = interleaved_mdec_transfer();
    run(&mut b, OUTPUT, 160);
    for y in 0..16 {
        for x in 0..16 {
            let gray = 8 + (2 * (y / 8) + x / 8) * 4;
            let expected = gray * 0x421;
            assert_eq!(b.read(0x3000 + 2 * (16 * y + x), Width::Half), Ok(expected));
        }
    }
    assert_eq!(read(&mut b, 0x2ffc), 0xa5a5_a5a5);
    assert_eq!(read(&mut b, 0x3200), 0xa5a5_a5a5);
    assert_eq!(read(&mut b, OUTPUT), 0x3200);
    assert_eq!(read(&mut b, DICR), 0x8383_0000);
}

#[test]
fn chopped_burst_updates_visible_counts_and_releases_cpu_for_its_window() {
    let mut b = Ps1Bus::new().unwrap();
    write(&mut b, DPCR, 0x800);
    write(&mut b, GP1, 0x0400_0002);
    arm(&mut b, GPU, 0x2000, 0x3456_0003, 0x1121_0101);
    assert!(b.io.dma_armed());
    for word in 1..=2 {
        assert_eq!(b.step_dma(), Ok(Some(1)));
        b.io.advance(1).unwrap();
        assert_eq!(read(&mut b, GPU), 0x2000 + 4 * word);
        assert_eq!(read(&mut b, GPU + 4), 0x3456_0003 - word);
    }
    for left in (1..=4).rev() {
        assert_eq!(b.step_dma(), Ok(None));
        assert_eq!(b.io.idle_budget(), left);
        b.io.advance(1).unwrap();
    }
    assert_eq!(b.step_dma(), Ok(Some(1)));
    assert_eq!(read(&mut b, GPU), 0x200c);
    assert_eq!(read(&mut b, GPU + 4), 0x3456_0000);
    assert_eq!(read(&mut b, GPU + 8), 0x0021_0101);
}

#[test]
fn cd_dma_finishes_an_oversized_block_with_the_hardware_padding_byte() {
    use crate::devices::cdrom::ACK_STOPPED;
    use obelisk_media::{DiscToc, SectorFormat};
    const CD: u32 = 0x1f80_10b0;
    for (mode, size, offset, pad) in [(0, 2048, 24, 8), (0x20, 2340, 12, 4)] {
        let raw = std::array::from_fn(|i| i as u8);
        let make = || {
            let mut b = Ps1Bus::new().unwrap();
            b.io.cdrom
                .mount(DiscToc::from_timeline(&[0], 0, 1).unwrap(), None);
            b.io.cdrom.write(2, mode).unwrap();
            b.io.cdrom.write(1, 0x0e).unwrap();
            b.io.advance_cdrom(ACK_STOPPED).unwrap();
            b.io.cdrom.write(0, 1).unwrap();
            b.io.cdrom.write(3, 7).unwrap();
            b.io.cdrom.write(0, 0).unwrap();
            b.io.cdrom.supply(&raw, Some(SectorFormat::Mode2));
            b.io.cdrom.write(3, 0x80).unwrap();
            write(&mut b, DPCR, 0x8000);
            arm(&mut b, CD, 0, 0x10000 | (size as u32 / 4 + 3), 0x1100_0000);
            b
        };
        let (mut b, mut scalar) = (make(), make());
        for (limit, words) in [(32, 1), (32, 31), (700, size as u32 / 4 - 32)] {
            transfer_words(&mut b, limit, words);
            for _ in 0..words {
                transfer_words(&mut scalar, 1, 1);
            }
            assert_eq!(&b.ram()[..size], &scalar.ram()[..size]);
            assert_eq!(b.io.cdrom.available(), scalar.io.cdrom.available());
            for reg in [DICR, STAT, CD, CD + 4, CD + 8] {
                assert_eq!(read(&mut b, reg), read(&mut scalar, reg));
            }
        }
        run(&mut b, CD, 700);
        run(&mut scalar, CD, 700);
        assert_eq!(b.ram(), scalar.ram());
        assert_eq!(&b.ram()[..size], &raw[offset..offset + size]);
        assert_eq!(&b.ram()[size..size + 12], &[raw[offset + size - pad]; 12]);
        assert_eq!(b.ram()[size + 12], 0);
        assert_eq!(b.io.cdrom.available(), 0);
    }
}

#[cfg(any(not(feature = "gpu-timing"), feature = "geometry-timing"))]
#[test]
fn dma_upload_groups_stop_before_command_completion() {
    let make = || {
        let mut b = Ps1Bus::new().unwrap();
        gp0(&mut b, &[0xa000_0000, 0, 0x0001_0040]);
        write(&mut b, GP1, 0x0400_0002);
        write(&mut b, DPCR, 0x800);
        for i in 0..32 {
            write(&mut b, 0x100 + 4 * i, 0x3000_0000 + i);
        }
        arm(&mut b, GPU, 0x100, 32, 0x1100_0001);
        b
    };
    let (mut b, mut scalar) = (make(), make());
    for (deadline, expected) in [(32, 1), (8, 7), (64, 23), (64, 1)] {
        transfer_words(&mut b, deadline, expected);
        for _ in 0..expected {
            transfer_words(&mut scalar, 1, 1);
        }
        for reg in [DICR, STAT, GPU, GPU + 4, GPU + 8, GP1] {
            assert_eq!(read(&mut b, reg), read(&mut scalar, reg));
        }
    }
    assert_eq!(read(&mut b, GPU + 8), 1);
    gp0(&mut b, &[0xc000_0000, 0, 0x0001_0040]);
    gp0(&mut scalar, &[0xc000_0000, 0, 0x0001_0040]);
    for i in 0..32 {
        let value = read(&mut b, GPU_PORT);
        assert_eq!(value, read(&mut scalar, GPU_PORT));
        assert_eq!(value, 0x3000_0000 + i);
    }
}

#[test]
fn dma_sound_fifo_prefix_matches_scalar_transfer_and_deadlines() {
    let make = || {
        let mut b = Ps1Bus::new().unwrap();
        b.write(0x1f80_1dac, Width::Half, 4).unwrap();
        b.write(0x1f80_1da6, Width::Half, 0x200).unwrap();
        b.write(0x1f80_1daa, Width::Half, 0x8020).unwrap();
        b.io.advance(768).unwrap();
        for i in 0..16 {
            write(&mut b, 0x100 + 4 * i, 0x0123_0000 + i);
        }
        write(&mut b, DPCR, 1 << 19);
        arm(&mut b, 0x1f80_10c0, 0x100, 16, 0x1100_0001);
        b
    };
    let (mut batch, mut scalar) = (make(), make());
    for (limit, words) in [(32, 1), (9, 8), (32, 6), (32, 1)] {
        transfer_words(&mut batch, limit, words);
        for _ in 0..words {
            transfer_words(&mut scalar, 1, 1);
        }
        for reg in [DICR, STAT, 0x1f80_10c8] {
            assert_eq!(read(&mut batch, reg), read(&mut scalar, reg));
        }
    }
    for b in [&mut batch, &mut scalar] {
        b.io.advance(768).unwrap();
        write(b, 0x1f80_1014, 0x2209_31e1);
        b.write(0x1f80_1da6, Width::Half, 0x200).unwrap();
        b.write(0x1f80_1daa, Width::Half, 0x8030).unwrap();
        b.io.advance(1536).unwrap();
        arm(b, 0x1f80_10c0, 0x200, 16, 0x1100_0000);
    }
    for (limit, words) in [(32, 1), (32, 14), (32, 1)] {
        transfer_words(&mut batch, limit, words);
        for _ in 0..words {
            transfer_words(&mut scalar, 1, 1);
        }
        assert_eq!(batch.ram(), scalar.ram());
    }
    for i in 0..16 {
        assert_eq!(read(&mut batch, 0x200 + 4 * i), 0x0123_0000 + i);
    }
}
