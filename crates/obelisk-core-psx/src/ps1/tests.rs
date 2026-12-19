use obelisk_media::{MediaError, MediaResult, ReadAt};

use super::{Halt, LoadError, MAX_PIXELS, Machine, PIXELS, RAM_SIZE};

const SECTOR: usize = 0x800;
const ENTRY: u32 = 0x8001_0000;
const HEADER_READ: &[(u64, usize)] = &[(0, SECTOR)];

struct File {
    bytes: Vec<u8>,
    len: u64,
    reads: Vec<(u64, usize)>,
}

impl File {
    fn new(payload: usize) -> Self {
        let mut file = Self {
            bytes: vec![0; SECTOR + payload],
            len: (SECTOR + payload) as u64,
            reads: Vec::new(),
        };
        file.bytes[..8].copy_from_slice(b"PS-X EXE");
        file.put(0x10, ENTRY);
        file.put(0x18, ENTRY);
        file.put(0x1c, payload as u32);
        file
    }

    fn program(words: &[u32]) -> Self {
        let mut file = Self::new(SECTOR);
        for (i, &word) in words.iter().enumerate() {
            file.put(SECTOR + i * 4, word);
        }
        file
    }

    fn put(&mut self, at: usize, word: u32) {
        self.bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    fn reject(&mut self, error: LoadError, reads: &[(u64, usize)]) {
        assert_eq!(Machine::load(self).err(), Some(error));
        assert_eq!(self.reads.as_slice(), reads);
    }
}

impl ReadAt for File {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        self.reads.push((offset, dst.len()));
        let at = usize::try_from(offset).map_err(|_| MediaError::Limit)?;
        let bytes = self
            .bytes
            .get(at..)
            .and_then(|rest| rest.get(..dst.len()))
            .ok_or(MediaError::Truncated)?;
        dst.copy_from_slice(bytes);
        Ok(())
    }
}

fn reject_fields(fields: &[(usize, u32)], expected: LoadError) {
    let mut file = File::new(SECTOR);
    for &(offset, value) in fields {
        file.put(offset, value);
    }
    assert_eq!(
        Machine::load(&mut file).err(),
        Some(expected),
        "{fields:x?}"
    );
    assert_eq!(file.reads.as_slice(), HEADER_READ);
}

#[test]
fn dma_batches_preserve_step_counts_and_ram_at_each_budget_boundary() {
    use cpu_r3000a::{Bus, Width::Word};
    let setup = || {
        let mut machine = Machine::load(&mut File::program(&[0; 16])).unwrap();
        for (addr, value) in [
            (0x1f80_10f0, 1 << 27),
            (0x1f80_10e0, 0x3ffc),
            (0x1f80_10e4, 1024),
            (0x1f80_10e8, 0x1100_0002),
        ] {
            machine.bus.write(addr, Word, value).unwrap();
        }
        machine
    };
    let mut grouped = setup();
    let mut scalar = setup();
    let mut work = super::CpuWork::default();
    let mut elapsed = 0;
    for cycles in [3, 1, 760, 257, 2, 1, 4] {
        let mut budget = cycles;
        assert_eq!(grouped.run_counted::<true>(&mut budget, &mut work), None);
        assert_eq!(budget, 0);
        for _ in 0..cycles {
            assert_eq!(scalar.step_devices(), 1);
            scalar.advance_time(1);
        }
        elapsed += cycles;
        assert_eq!(work.dma_steps, elapsed.min(1024));
        assert_eq!(grouped.cpu.pc(), scalar.cpu.pc());
        assert_eq!(grouped.ram(), scalar.ram());
        assert_eq!(
            grouped.bus.io.timing.ticks_to_field_end(),
            scalar.bus.io.timing.ticks_to_field_end()
        );
    }
    assert!(work.dma_grouped_steps > 0);
    assert!(work.dma_grouped_steps < work.dma_steps);
}

#[test]
fn ram_waits_end_before_the_load_delay_slot_at_each_tick_boundary() {
    let program = [
        0x8c03_0200, // lw r3,0x200(zero)
        0x8c04_0204, // lw r4,0x204(zero)
        0,           // commit r4
        0x0000_000d, // break
    ];
    for budget in 1..=14 {
        let mut machine = Machine::load(&mut File::program(&program)).unwrap();
        machine.bus.ram_mut()[0x200..0x208].copy_from_slice(&[11, 0, 0, 0, 22, 0, 0, 0]);
        let (elapsed, fetched) = machine.cpu.run_plain_until_scalar(&mut machine.bus, budget);
        let (ticks, retired, r3, r4) = match budget {
            1..=5 => (0, 0, 0, 0),
            6..=11 => (6, 1, 0, 0),
            12 => (12, 2, 11, 0),
            _ => (13, 3, 11, 22),
        };
        assert_eq!(elapsed, ticks);
        assert_eq!(machine.pc(), ENTRY + retired * 4);
        assert_eq!((machine.cpu.reg(3), machine.cpu.reg(4)), (r3, r4));
        assert_eq!(fetched, (ticks < budget).then(|| program[retired as usize]));
    }
}

#[test]
fn batched_execution_matches_single_steps_across_live_code_and_timer_reads() {
    use emu_common::state::{State, Stream};

    let program = [
        0x3c09_8001, // lui t1,0x8001 (code base)
        0x3c0a_2508, // lui t2,0x2508
        0x354a_0005, // ori t2,t2,5 (addiu t0,t0,5)
        0xad2a_0020, // patch instruction 8
        0x3c0b_1f80, // lui t3,0x1f80
        0x356b_1100, // ori t3,t3,0x1100 (timer 0)
        0xad60_0000, // reset timer count
        0x0000_0000,
        0x0000_000d, // replaced before the first fetch
        0xac08_0200, // sw t0,0x200(zero)
        0x8c0c_0200, // lw t4,0x200(zero)
        0x0188_6821, // addu t5,t4,t0 in load delay slot
        0x956e_0000, // lhu t6,0(t3)
        0x1000_fffa, // branch to instruction 8
        0xac0e_0204, // save sampled timer in branch delay slot
    ];
    let mut batched = Machine::load(&mut File::program(&program)).unwrap();
    let mut scalar = Machine::load(&mut File::program(&program)).unwrap();
    let mut traced = Machine::load(&mut File::program(&program)).unwrap();
    let mut work = super::CpuWork::default();
    let mut elapsed = 0;
    for count in [1, 4, 11, 756, 1, 2048, 37] {
        let mut cycles = 0;
        for _ in 0..count {
            let ticks = scalar.step_devices();
            scalar.advance_time(ticks as u32);
            cycles += ticks;
        }
        elapsed += cycles;
        let mut traced_budget = cycles;
        assert_eq!(
            traced.run_counted::<true>(&mut traced_budget, &mut work),
            None
        );
        assert_eq!(traced_budget, 0);
        let mut budget = cycles;
        assert_eq!(batched.run_budget(&mut budget), None);
        assert_eq!(budget, 0);
        assert_eq!(
            work.ordinary + work.scalar_retired + work.ram_wait_ticks,
            elapsed
        );
        assert_eq!(batched.halt(), None);
        let cpu_state = |machine: &mut Machine| {
            let mut bytes = [0; 256];
            machine.cpu.state(&mut Stream::Write(&mut bytes)).unwrap();
            bytes
        };
        assert_eq!(cpu_state(&mut batched), cpu_state(&mut scalar));
        assert_eq!(batched.ram(), scalar.ram());
        assert_eq!(cpu_state(&mut traced), cpu_state(&mut scalar));
        assert_eq!(traced.ram(), scalar.ram());
    }
    assert_eq!(work.scheduler.mmio[4], 1); // Only the count reset is scalar.
    assert!(batched.cpu.reg(8) > 5);
}

#[test]
fn a_changing_count_is_never_a_read_only_loop_invariant() {
    let mut m = Machine::load(&mut File::program(&[
        0x3c08_bf80, // lui t0,0xbf80
        0x9509_1120, // lhu t1,timer2
        0x1000_fffe,
        0,
    ]))
    .unwrap();
    let mut work = super::CpuWork::default();
    assert_eq!(m.run_counted::<true>(&mut 601, &mut work), None);
    assert_eq!(m.cpu.reg(9), 598);
    assert_eq!(work.scheduler.period_ticks, 0);
    assert_eq!(work.scheduler.mmio[4], 0);
}

#[test]
fn timer_mode_polls_still_sample_both_paths() {
    let mut m = Machine::load(&mut File::program(&[
        0x3c08_bf80,
        0x9500_1104,
        0x1000_fffe,
        0,
    ]))
    .unwrap();
    let mut work = super::CpuWork::default();
    assert_eq!(m.run_counted::<true>(&mut 9000, &mut work), None);
    assert!(work.plain.timed > 0 && work.plain.timed < work.plain.calls);
    assert!(work.scalar.timed > 0 && work.scalar.timed < work.scalar.calls);
}

#[cfg(feature = "geometry-timing")]
#[test]
fn gpustat_polling_matches_single_steps_through_active_rows() {
    let program = [
        0x3c08_bf80, // lui t0,0xbf80
        0x8d09_1814, // lw t1,GPUSTAT
        0x0000_0000,
        0x1000_fffd, // repeat the read
        0x0149_5026, // xor t2,t2,t1 in the branch delay slot
    ];
    let mut batched = Machine::load(&mut File::program(&program)).unwrap();
    let mut scalar = Machine::load(&mut File::program(&program)).unwrap();
    let mut work = super::CpuWork::default();
    for cycles in [1, 2, 17, 40_000, 412, 2021, 505, 1, 3200, 7] {
        let mut budget = cycles;
        assert_eq!(batched.run_counted::<true>(&mut budget, &mut work), None);
        assert_eq!(budget, 0);
        for _ in 0..cycles {
            assert_eq!(scalar.step_devices(), 1);
            scalar.advance_time(1);
        }
        assert_eq!(batched.pc(), scalar.pc());
        assert_eq!(batched.cpu.reg(9), scalar.cpu.reg(9));
        assert_eq!(batched.cpu.reg(10), scalar.cpu.reg(10));
    }
    assert!(work.scalar.calls < 6000);
}

#[test]
fn sector_deadline_stops_the_cpu_before_at_or_after_a_scalar_timer_read() {
    use obelisk_media::{DiscToc, SectorFormat};

    let program = [
        0x3c08_1f80, // lui t0,0x1f80
        0,           // nop
        0x9509_1100, // lhu t1,0x1100(t0) (timer 0)
        0,           // nop
        0x0000_000d, // break
    ];
    for due in [2, 3, 4] {
        let mut machine = Machine::load(&mut File::program(&program)).unwrap();
        let cd = &mut machine.bus.io.cdrom;
        cd.mount(DiscToc::from_timeline(&[0], 0, 10).unwrap(), None);
        cd.write(1, 0x06).unwrap(); // ReadN
        cd.advance(cd.ticks_to_event()).unwrap();
        cd.write(0, 1).unwrap();
        cd.write(3, 7).unwrap(); // acknowledge the command
        cd.advance(cd.ticks_to_event() - due).unwrap();

        let mut left = 10;
        assert_eq!(machine.run_budget(&mut left), Some(0));
        assert_eq!(machine.pc(), ENTRY + due * 4);
        assert_eq!(left, 10 - u64::from(due));
        machine
            .bus
            .io
            .cdrom
            .supply(&[0; 2352], Some(SectorFormat::Mode2));
        assert_eq!(machine.run_budget(&mut left), None);
        assert_eq!(
            machine.halt(),
            Some(Halt::Exception {
                pc: ENTRY + 16,
                code: 9
            })
        );
        assert_eq!(left, 5);
    }
}

#[test]
fn aliases_preserve_virtual_registers_and_accept_the_last_instruction() {
    let segments = [0, 0x8000_0000, 0xa000_0000];
    for (i, load_segment) in segments.into_iter().enumerate() {
        let pc_segment = segments[(i + 1) % 3];
        let data_segment = segments[(i + 2) % 3];
        let mut file = File::new(SECTOR);
        let entry = pc_segment | 0x001f_fffc;
        let gp = data_segment | 0x0001_2220;
        let stack_base = load_segment | 0x001e_0000;
        file.put(0x10, entry);
        file.put(0x14, gp);
        file.put(0x18, load_segment | 0x001f_f800);
        file.put(0x28, data_segment | 0x001f_f7fc);
        file.put(0x2c, 4);
        file.put(0x30, stack_base);
        file.put(0x34, 0x180);
        file.put(2 * SECTOR - 4, 0x0000_000d);
        let mut machine = Machine::load(&mut file).unwrap();
        assert_eq!(machine.cpu.pc(), entry);
        assert_eq!(machine.cpu.reg(28), gp);
        assert_eq!(machine.cpu.reg(29), stack_base + 0x180);
        assert_eq!(machine.cpu.reg(30), stack_base + 0x180);
        let event = Halt::Exception { pc: entry, code: 9 };
        assert_eq!(machine.run_frame(), Some(event));
    }
}

#[test]
fn full_ram_payload_has_contiguous_bounded_reads() {
    let mut file = File::new(RAM_SIZE);
    file.put(0x18, 0);
    file.put(0x28, ENTRY);
    file.put(SECTOR, 0x1234_5678);
    file.put(SECTOR + RAM_SIZE - 4, 0x8765_4321);
    let machine = Machine::load(&mut file).unwrap();
    assert_eq!(machine.ram().len(), RAM_SIZE);
    assert_eq!(machine.ram(), &file.bytes[SECTOR..]);
    assert_eq!(file.reads[0], (0, SECTOR));
    let mut next = 0;
    for (offset, count) in file.reads {
        assert_eq!(offset, next);
        assert!((1..=64 * 1024).contains(&count));
        next += count as u64;
    }
    assert_eq!(next, file.len);
}

#[test]
fn size_limits_and_short_reads_do_not_trigger_unbounded_reads() {
    let truncated = LoadError::Media(MediaError::Truncated);
    for (len, error, reads) in [
        (0, truncated, &[][..]),
        (SECTOR as u64 - 1, truncated, &[][..]),
        (2 * SECTOR as u64 - 1, truncated, HEADER_READ),
        (2 * SECTOR as u64 + 1, LoadError::InvalidSize, HEADER_READ),
        (
            (SECTOR + RAM_SIZE + 1) as u64,
            LoadError::InvalidSize,
            &[][..],
        ),
        (u64::MAX, LoadError::InvalidSize, &[][..]),
    ] {
        let mut file = File::new(SECTOR);
        file.len = len;
        file.reject(error, reads);
    }
    let mut short = File::new(SECTOR);
    short.bytes.truncate(2 * SECTOR - 1);
    short.reject(truncated, &[(0, SECTOR), (SECTOR as u64, SECTOR)]);
    let mut bad_header = File::new(SECTOR);
    bad_header.bytes.truncate(7);
    bad_header.reject(truncated, HEADER_READ);
}

#[test]
fn malformed_sizes_magic_and_unsupported_data_fields_are_rejected() {
    let mut file = File::new(SECTOR);
    file.bytes[7] ^= 1;
    file.reject(LoadError::InvalidMagic, HEADER_READ);
    for size in [0, 4, 0x7fc, 0x801, RAM_SIZE as u32 + 0x800, 0xffff_f800] {
        reject_fields(&[(0x1c, size)], LoadError::InvalidSize);
    }
    for offset in [0x08, 0x0c, 0x20, 0x24] {
        reject_fields(&[(offset, 1)], LoadError::UnsupportedHeader);
    }
}

#[test]
fn all_address_fields_require_aligned_primary_ram_not_mirrors() {
    for (field, value) in [
        (0x10, ENTRY + 2),
        (0x10, 0xc001_0000),
        (0x10, 0xa021_0000),
        (0x14, ENTRY + 1),
        (0x14, 0x2001_0000),
        (0x14, 0x1f80_0000),
        (0x18, ENTRY + 1),
        (0x18, 0x0020_0000),
        (0x18, 0x801f_f804),
        (0x18, 0xffff_fffc),
        (0x28, ENTRY + 2),
        (0x28, 0xbfc0_0000),
        (0x2c, 2),
    ] {
        reject_fields(&[(field, value)], LoadError::InvalidAddress);
    }
    for (start, len) in [(0xa01f_fffc, 8), (0x1000, 0xffff_fffc)] {
        reject_fields(&[(0x28, start), (0x2c, len)], LoadError::InvalidAddress);
    }
}

#[test]
fn entry_and_bss_bounds_use_physical_coordinates() {
    for entry in [0xa000_fffc, 0x0001_0800] {
        reject_fields(&[(0x10, entry)], LoadError::EntryOutsidePayload);
    }
    for (start, len) in [
        (0xa000_fffc, 8),
        (0xa001_07fc, 8),
        (0x0001_0010, 4),
        (0x0000_fffc, 0x808),
    ] {
        reject_fields(&[(0x28, start), (0x2c, len)], LoadError::SectionOverlap);
    }
}

#[test]
fn stack_offset_requires_a_base_and_cannot_escape_its_bank() {
    for (base, offset) in [
        (0, 4),
        (ENTRY + 1, 0),
        (ENTRY, 2),
        (0x0020_0000, 0),
        (0x801f_fffc, 4),
        (0xa01f_fffc, 8),
        (0xa000_8000, 0x6000_0000),
        (0x0000_0400, 0x8000_0000),
    ] {
        reject_fields(&[(0x30, base), (0x34, offset)], LoadError::InvalidAddress);
    }
}

#[test]
fn reset_restores_cpu_bss_and_payload_in_the_same_ram_without_the_source() {
    let mut file = File::program(&[
        0x2508_0001,
        0x27bd_fff0,
        0xac08_0100,
        0x1000_0001,
        0x0000_000c,
    ]);
    file.put(0x28, 0xa000_0100);
    file.put(0x2c, 16);
    let mut machine = Machine::load(&mut file).unwrap();
    drop(file);
    let ptr = machine.ram().as_ptr();
    let initial = machine.ram().to_vec();
    let event = Some(Halt::Exception {
        pc: ENTRY + 16,
        code: 8,
    });
    for _ in 0..2 {
        assert_eq!(machine.halt(), None);
        assert_eq!(machine.cpu.pc(), ENTRY);
        assert_eq!(machine.cpu.reg(8), 0);
        assert_eq!(machine.cpu.reg(28), 0);
        assert_eq!(machine.cpu.reg(29), 0x801f_ff00);
        assert_eq!(machine.cpu.reg(30), 0x801f_ff00);
        assert_eq!(machine.run_frame(), event);
        assert_eq!(&machine.ram()[0x100..0x104], &1u32.to_le_bytes());
        assert_eq!(machine.cpu.reg(29), 0x801f_fef0);
        assert_eq!(machine.halt(), event);
        let frozen_pc = machine.cpu.pc();
        assert_eq!(machine.run_frame(), None);
        assert_eq!(machine.cpu.pc(), frozen_pc);
        machine.ram_mut().fill(0xa5);
        machine.reset();
        assert_eq!(machine.ram(), initial.as_slice());
        assert_eq!(machine.ram().as_ptr(), ptr);
    }
}

#[test]
fn bios_call_freezes_instead_of_returning_success() {
    let mut machine = Machine::load(&mut File::program(&[0x0c00_0028, 0, 0x2408_0001])).unwrap();
    let event = Some(Halt::Unsupported {
        pc: 0x8000_00a0,
        access: Some(crate::ps1::Access::Fetch(0x8000_00a0)),
    });
    assert_eq!(machine.run_frame(), event);
    assert_eq!(machine.cpu.reg(31), ENTRY + 8);
    assert_eq!(machine.run_frame(), None);
    assert_eq!(machine.cpu.reg(8), 0);
    assert_eq!(machine.halt(), event);
    machine.reset();
    assert_eq!(machine.run_frame(), event);
}

#[test]
fn disabled_coprocessor_fault_and_unimplemented_operation_are_distinct() {
    let pc = ENTRY + 8;
    for (status_hi, opcode, halt) in [
        (0, 0x4a00_0001, Halt::Exception { pc, code: 11 }), // RTPS, CU2 off
        (0x4000, 0x4a00_003b, Halt::Unsupported { pc, access: None }), // undocumented command
    ] {
        let mut file = File::program(&[0x3c08_0000 | status_hi, 0x4088_6000, opcode]);
        let mut machine = Machine::load(&mut file).unwrap();
        assert_eq!(machine.run_frame(), Some(halt));
        assert_eq!(machine.run_frame(), None);
        assert_eq!(machine.halt(), Some(halt));
    }
}

#[test]
fn cpu_loop_reaches_the_first_ntsc_field_boundary() {
    let mut machine = Machine::load(&mut File::program(&[0x2508_0001, 0x1000_fffe, 0])).unwrap();
    assert_eq!(machine.run_frame(), None);
    assert_eq!(machine.cpu.reg(8), 188_707);
    assert_eq!(machine.cpu.pc(), ENTRY);
}

#[test]
fn the_cpu_runs_and_takes_a_timer_irq_while_the_gpu_draws_a_fill() {
    use cpu_r3000a::{Bus, Width};
    let mut machine = Machine::load(&mut File::program(&[
        0x4089_6000,
        0xad0a_1810,
        0xad00_1810,
        0xad0b_1810,
        0xac0c_0100,
        0x1000_ffff,
        0,
    ]))
    .unwrap();
    machine.cpu.set_reg(8, 0x1f80_0000);
    machine.cpu.set_reg(9, 0x401);
    machine.cpu.set_reg(10, 0x0200_00ff);
    machine.cpu.set_reg(11, 0x01ff_03ff);
    machine.cpu.set_reg(12, u32::MAX);
    // The handler records EPC and GPUSTAT, then stops.
    for (i, word) in [
        0x401a_7000u32,
        0,
        0x8d1b_1814,
        0xac1a_0104,
        0xac1b_0108,
        0x0000_000d,
    ]
    .into_iter()
    .enumerate()
    {
        machine
            .bus
            .write(0x80 + i as u32 * 4, Width::Word, word)
            .unwrap();
    }
    machine.bus.write(0x1f80_1128, Width::Half, 128).unwrap();
    machine.bus.write(0x1f80_1124, Width::Half, 0x10).unwrap();
    machine.bus.write(0x1f80_1074, Width::Half, 1 << 6).unwrap();
    assert_eq!(
        machine.run_frame(),
        Some(Halt::Exception {
            pc: 0x8000_0094,
            code: 9
        })
    );
    // The store after the fill ran at once, and the IRQ found the CPU in
    // its loop with the GPU still drawing: FIFO empty, not ready.
    assert_eq!(machine.bus.read(0x100, Width::Word), Ok(u32::MAX));
    assert_eq!(machine.bus.read(0x104, Width::Word), Ok(ENTRY + 20));
    let status = machine.bus.read(0x108, Width::Word).unwrap();
    assert_eq!(status & (1 << 26 | 1 << 28), 1 << 28);
    assert_eq!(machine.bus.read(0x1f80_1070, Width::Half), Ok(1 << 6));
}

#[test]
fn audio_field_quota_accumulates_without_drift_even_if_guest_halts() {
    let mut machine = Machine::load(&mut File::program(&[0x0000_000d])).unwrap();
    for _ in 0..2 {
        let mut total = 0u64;
        for field in 1..=512 {
            assert_eq!(machine.run_frame().is_some(), field == 1);
            assert!((737..=738).contains(&machine.audio_frames()));
            total += machine.audio_frames() as u64;
            assert_eq!(total, field * 44_100 * 23_933 / 1_431_818);
        }
        machine.reset();
        assert_eq!(machine.audio_frames(), 0);
    }
}

#[test]
fn queued_fills_drain_on_the_gpu_across_fields_and_reset_clears_the_queue() {
    let mut file = File::program(&[
        0x3c08_1f80, // lui r8, 0x1f80
        0x3c09_0200, // r9 = fill command, red
        0x3529_00ff,
        0x3c0a_01ff, // r10 = 1024 x 511
        0x354a_03ff,
        0x3c0c_0300, // GP1(03h): display on
        0xad0c_1814,
        0xad09_1810, // the fill
        0xad00_1810,
        0xad0a_1810,
        0x3c09_8000, // r9 = copy command
        0x240d_0003, // three copies of all of VRAM onto itself
        0x256b_0001, // loop: r11 += 1
        0xad09_1810,
        0xad00_1810,
        0xad00_1810,
        0x156d_fffb,
        0xad00_1810, // size 0: 1024 x 512
        0x3c0f_0400, // r15 = GPUSTAT bit 26
        0x8d0e_1814, // poll: r14 = GPUSTAT
        0x2610_0001, // r16 += 1
        0x01cf_7024, // r14 &= r15
        0x11c0_fffc, // until ready for a command
        0,
        0x0000_000d,
    ]);
    let mut machine = Machine::load(&mut file).unwrap();
    let mut out: Box<[u32; MAX_PIXELS]> = vec![0; MAX_PIXELS].try_into().unwrap();
    use cpu_r3000a::{Bus, Width};
    let ready = |machine: &mut Machine| {
        machine.bus.read(0x1f80_1814, Width::Word).unwrap() & (1 << 26) != 0
    };
    // The fill takes 35,666 ticks and each copy 659,456: the fill draws at
    // once and twelve words wait in the FIFO; the GPU finishes in the
    // fourth field.
    for _ in 0..2 {
        machine.scanout(&mut out);
        assert!(out[..PIXELS].iter().all(|&p| p == 0));
        let mut polls = 0;
        for _ in 0..3 {
            assert_eq!(machine.run_frame(), None);
            assert_eq!(machine.cpu.reg(11), 3);
            assert!(machine.cpu.reg(16) > polls);
            polls = machine.cpu.reg(16);
            assert!(!ready(&mut machine));
        }
        machine.scanout(&mut out);
        assert!(out[..PIXELS].iter().all(|&p| p == 0x00ff_0000));
        assert_eq!(
            machine.run_frame(),
            Some(Halt::Exception {
                pc: ENTRY + 24 * 4,
                code: 9
            })
        );
        assert!(ready(&mut machine));
        machine.reset();
        assert!(ready(&mut machine));
    }
    // A reset in the middle of the queue leaves the GPU idle at once.
    assert_eq!(machine.run_frame(), None);
    assert!(!ready(&mut machine));
    machine.reset();
    assert!(ready(&mut machine));
}

mod display;
mod firmware;

mod polygon_bench {
    use crate::devices::gpu::Gpu;
    use crate::ps1::{HEIGHT, PIXELS, WIDTH};
    use std::{hint::black_box, time::Instant};

    #[cfg(not(debug_assertions))]
    mod composition;
    #[cfg(not(debug_assertions))]
    mod indexed;

    const ORIGIN: usize = 32;
    const SIDE: usize = 128;
    const END: usize = ORIGIN + SIDE;
    const COVERED: u32 = (SIDE * SIDE) as u32;

    fn xy(x: usize, y: usize) -> u32 {
        ((y as u32) << 16) | x as u32
    }

    fn submit(gpu: &mut Gpu, packet: &[u32]) -> u32 {
        packet
            .iter()
            .map(|&word| gpu.write_now(word).unwrap())
            .sum()
    }

    fn expected_pixel(x: usize, y: usize, shaded: bool) -> u32 {
        const DITHER: [[i32; 4]; 4] = [
            [-4, 0, -3, 1],
            [2, -2, 3, -1],
            [-3, 1, -4, 0],
            [3, -1, 2, -2],
        ];
        if !(ORIGIN..END).contains(&x) || !(ORIGIN..END).contains(&y) {
            return 0;
        }
        if !shaded {
            return 0x00ff_0000;
        }
        let distance_to_diagonal = x.abs_diff(y) as i32;
        let expand = |channel: i32| {
            let bits = ((channel + DITHER[y & 3][x & 3]) >> 3) as u32;
            (bits << 3) | (bits >> 2)
        };
        (expand(32 + distance_to_diagonal) << 16)
            | (expand(192 - distance_to_diagonal) << 8)
            | expand(128)
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_polygon_microbenchmark -- --ignored --nocapture"]
    fn desktop_polygon_microbenchmark() {
        const WARMUPS: u32 = 8;
        const REPETITIONS: u32 = 256;
        let tl = xy(ORIGIN, ORIGIN);
        let tr = xy(END, ORIGIN);
        let bl = xy(ORIGIN, END);
        let br = xy(END, END);
        let flat = [0x2800_00ff, tr, tl, br, bl];
        let edge = 0x0080_40a0;
        let seam = 0x0080_c020;
        let gouraud = [0x3800_0000 | edge, tr, seam, tl, seam, br, edge, bl];
        println!(
            "Desktop GP0 packet submission + raster on {}-{} (debug assertions: {}); {WARMUPS} warmups, {REPETITIONS} measured {SIDE}x{SIDE} quads per case, {COVERED} covered pixels each. Host time only; setup and scanout excluded.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions)
        );
        for (name, shaded, packet) in [
            ("flat opaque", false, &flat[..]),
            ("Gouraud opaque with dithering", true, &gouraud[..]),
        ] {
            let mut gpu = Gpu::new().unwrap();
            gpu.write_gp1(0x0300_0000).unwrap();
            let setup = [
                0xe300_0000,
                0xe400_0000 | (((HEIGHT - 1) as u32) << 10) | (WIDTH - 1) as u32,
                0xe100_0000 | (u32::from(shaded) << 9),
            ];
            assert_eq!(submit(&mut gpu, &setup), 0);
            for _ in 0..WARMUPS {
                assert_eq!(submit(&mut gpu, packet), COVERED);
            }
            assert_eq!(
                submit(&mut gpu, &[0x0200_0000, tl, xy(SIDE, SIDE)]),
                COVERED
            );
            let mut work = 0;
            let start = Instant::now();
            for _ in 0..REPETITIONS {
                work += submit(black_box(&mut gpu), black_box(packet));
            }
            let _ = black_box((work, &gpu));
            let elapsed = start.elapsed();
            assert_eq!(work, COVERED * REPETITIONS);
            let mut pixels = vec![0; PIXELS];
            gpu.scanout_reset(pixels.as_mut_slice().try_into().unwrap());
            for (i, &pixel) in pixels.iter().enumerate() {
                let (x, y) = (i % WIDTH, i / WIDTH);
                assert_eq!(pixel, expected_pixel(x, y, shaded), "{name} ({x}, {y})");
            }
            let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
            println!(
                "{name}: {elapsed:?}, {ns:.2} ns/primitive, {:.2} ns/covered pixel",
                ns / f64::from(COVERED)
            );
        }
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_texture_microbenchmark -- --ignored --nocapture"]
    fn desktop_texture_microbenchmark() {
        use std::time::Duration;

        const TILE: usize = 32;
        const TEXELS: u32 = (TILE * TILE) as u32;
        const PRIME_X: usize = ORIGIN + 2 * TILE;
        const SOURCE_X: usize = 512;
        const SOURCE_Y: usize = 256;
        const PAGE: u32 = ((2 << 7) | ((SOURCE_Y / 256) << 4) | (SOURCE_X / 64)) as u32;
        const BACKGROUND: u16 = 0x03e0;
        const WARMUPS: u32 = 8;
        const REPETITIONS: u32 = 2048;

        let texture: [u16; TILE * TILE] = core::array::from_fn(|i| {
            let (u, v) = (i % TILE, i / TILE);
            if i == 1 {
                0x8000
            } else {
                (u | (v << 5) | ((u ^ v) << 10) | ((i & 1) << 15)) as u16
            }
        });
        let uv = |u: usize, v: usize| (u | (v << 8)) as u32;
        let quad = |x| {
            [
                0x2d00_0000,
                xy(x, ORIGIN),
                uv(0, 0),
                xy(x + TILE, ORIGIN),
                (PAGE << 16) | uv(TILE, 0),
                xy(x, ORIGIN + TILE),
                uv(0, TILE),
                xy(x + TILE, ORIGIN + TILE),
                uv(TILE, TILE),
            ]
        };
        let primer = quad(PRIME_X);
        let draw = quad(ORIGIN);
        let expected = |x, y| {
            if (ORIGIN..ORIGIN + TILE).contains(&y) {
                for left in [PRIME_X, ORIGIN] {
                    if (left..left + TILE).contains(&x) {
                        let pixel = texture[(y - ORIGIN) * TILE + (x - left)];
                        if pixel != 0 {
                            return pixel;
                        }
                    }
                }
            }
            BACKGROUND
        };
        println!(
            "Desktop GP0(2Dh) raw direct-15-bit quads on {}-{} (debug assertions: {}): {WARMUPS} priming quads and {REPETITIONS} measured {TILE}x{TILE} quads per case, {TEXELS} covered pixels each. Warm reuses the primed 2 KiB texture; cold issues GP0(01h) before each draw, outside the timer. Host packet submission + raster only; setup and readback excluded.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions)
        );
        for (name, cold) in [("warm cache", false), ("cleared cache", true)] {
            let mut gpu = Gpu::new().unwrap();
            let setup = [
                0xe300_0000,
                0xe400_0000 | (((HEIGHT - 1) as u32) << 10) | (WIDTH - 1) as u32,
                0x0200_ff00,
                0,
                xy(WIDTH, HEIGHT),
                0xa000_0000,
                xy(SOURCE_X, SOURCE_Y),
                xy(TILE, TILE),
            ];
            assert_eq!(submit(&mut gpu, &setup), PIXELS as u32);
            for &[low, high] in texture.as_chunks::<2>().0 {
                let word = u32::from(low) | (u32::from(high) << 16);
                assert_eq!(gpu.write_now(word).unwrap(), 0);
            }
            for _ in 0..WARMUPS {
                assert_eq!(submit(&mut gpu, &primer), TEXELS);
            }

            let mut elapsed = Duration::ZERO;
            for _ in 0..REPETITIONS {
                if cold {
                    assert_eq!(gpu.write_now(0x0100_0000).unwrap(), 0);
                }
                let start = Instant::now();
                let work = submit(black_box(&mut gpu), black_box(&draw));
                let _ = black_box(&gpu);
                elapsed += start.elapsed();
                assert_eq!(work, TEXELS);
            }

            assert_eq!(submit(&mut gpu, &[0xc000_0000, 0, xy(WIDTH, HEIGHT)]), 0);
            for y in 0..HEIGHT {
                for x in (0..WIDTH).step_by(2) {
                    let pair = gpu.read_gp0().unwrap();
                    let pixels = [pair as u16, (pair >> 16) as u16];
                    let colors = [expected(x, y), expected(x + 1, y)];
                    assert_eq!(pixels, colors, "{name} pair at ({x}, {y})");
                }
            }
            let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
            println!(
                "{name}: {elapsed:?}, {ns:.2} host ns/primitive, {:.2} host ns/covered pixel",
                ns / f64::from(TEXELS)
            );
        }
    }
}

mod dma {
    use super::{File, MAX_PIXELS, Machine, PIXELS};
    use crate::ps1::bus::Ps1Bus;
    use cpu_r3000a::Bus;
    use cpu_r3000a::Width::{Half, Word};
    use std::time::{Duration, Instant};

    const GPU_MADR: u32 = 0x1f80_10a0;
    const GPU_CHCR: u32 = GPU_MADR + 8;
    const OTC_MADR: u32 = 0x1f80_10e0;
    const OTC_CHCR: u32 = OTC_MADR + 8;
    const DPCR: u32 = 0x1f80_10f0;
    const GP1: u32 = 0x1f80_1814;
    const BUSY: u32 = 1 << 24;
    const END: u32 = 0x00ff_ffff;

    fn enable_gpu_list(bus: &mut Ps1Bus) {
        bus.write(DPCR, Word, 1 << 11).unwrap();
        bus.write(GP1, Word, 0x0300_0000).unwrap();
        bus.write(GP1, Word, 0x0400_0002).unwrap();
    }

    fn fill_node(bus: &mut Ps1Bus, at: u32, next: u32, color: u32, origin: u32) {
        let header = (3 << 24) | next;
        let words = [header, 0x0200_0000 | color, origin, 0x0001_0010];
        for (i, word) in words.into_iter().enumerate() {
            bus.write(at + 4 * i as u32, Word, word).unwrap();
        }
    }

    fn start_list(bus: &mut Ps1Bus, at: u32) {
        bus.write(GPU_MADR, Word, at).unwrap();
        bus.write(GPU_CHCR, Word, BUSY | 0x401).unwrap();
    }

    #[test]
    fn arbitration_matches_single_steps_at_bus_handoffs_and_chop_deadlines() {
        use emu_common::state::{State, Stream};
        // GP1 enables a stalled request in the middle of a CPU budget.
        // The following loop updates RAM while transfers yield the bus.
        let program = [
            0x3c08_1f80,
            0x3c09_0400,
            0x3529_0002,
            0xad09_1814,
            0x254a_0001,
            0xac0a_0400,
            0x1000_fffd,
            0,
        ];
        for (block, control) in [(0x0004_0002, 0x0100_0201), (8, 0x0121_0101)] {
            let setup = || {
                let mut m = Machine::load(&mut File::program(&program)).unwrap();
                m.bus.write(DPCR, Word, 1 << 11).unwrap();
                m.bus.write(GPU_MADR, Word, 0x2000).unwrap();
                m.bus.write(GPU_MADR + 4, Word, block).unwrap();
                m.bus.write(GPU_CHCR, Word, control).unwrap();
                m.bus.write(0x1f80_10f4, Word, 0x0084_0000).unwrap();
                m
            };
            let (mut batched, mut scalar) = (setup(), setup());
            let mut work = super::super::CpuWork::default();
            for cycles in [3, 3, 1, 4, 2, 1, 5, 2, 12, 51] {
                let mut left = cycles;
                assert_eq!(batched.run_counted::<true>(&mut left, &mut work), None);
                assert_eq!(left, 0);
                for _ in 0..cycles {
                    assert_eq!(scalar.step_devices(), 1);
                    scalar.advance_time(1);
                }
                let snapshot = |m: &mut Machine| {
                    let mut bytes = [0; 256];
                    m.cpu.state(&mut Stream::Write(&mut bytes)).unwrap();
                    let regs = [GPU_MADR, GPU_MADR + 4, GPU_CHCR, 0x1f80_10f4, 0x1f80_1070]
                        .map(|addr| m.bus.read(addr, Word).unwrap());
                    (bytes, regs, m.bus.io.cpu_turn())
                };
                assert_eq!(snapshot(&mut batched), snapshot(&mut scalar));
                assert_eq!(batched.ram(), scalar.ram());
            }
            assert_eq!(work.dma_steps, 8);
            assert_eq!(batched.bus.read(GPU_CHCR, Word).unwrap() & BUSY, 0);
            assert_ne!(batched.bus.read(0x1f80_1070, Word).unwrap() & 8, 0);
        }
    }

    #[test]
    fn two_pad_bytes_raise_successive_irqs_while_dma_walks_an_empty_ordering_table() {
        use cpu_r3000a::Width::Byte;
        const SIO: u32 = 0x1f80_1040;
        const I_STAT: u32 = 0x1f80_1070;
        const TABLE: u32 = 0x2000;

        let mut code = vec![
            0xa10a_0000, // sb r10,0(r8): select the pad
            0x952f_0000, // lhu r15,0(r9): poll IRQ7
            0,
            0x31ef_0080,
            0x11e0_fffc,
            0,
            0xa10b_0000, // sb r11,0(r8): start the read command
        ];
        // Wait for the previous /ACK pulse to rise before clearing its latch.
        code.extend([0; 166]);
        code.extend([
            0xa50d_000a, // sh r13,10(r8): clear SIO IRQ
            0xa52e_0000, // sh r14,0(r9): acknowledge IRQ7
            0x952f_0000, // wait for the second /ACK
            0,
            0x31ef_0080,
            0x11e0_fffc,
            0,
            0x2410_0001, // signal success
            0x1000_ffff,
            0,
        ]);
        let mut m = Machine::load(&mut File::program(&code)).unwrap();
        for (reg, value) in [
            (8, SIO),
            (9, I_STAT),
            (10, 1),
            (11, 0x42),
            (13, 0x1013),
            (14, !0x80),
        ] {
            m.cpu.set_reg(reg, value);
        }
        m.bus.write(SIO + 8, Half, 0x0d).unwrap();
        m.bus.write(SIO + 14, Half, 0x88).unwrap();
        m.bus.write(SIO + 10, Half, 0x1003).unwrap();
        enable_gpu_list(&mut m.bus);
        m.bus.write(TABLE, Word, TABLE).unwrap();
        start_list(&mut m.bus, TABLE);
        let mut clocks = 5_000;
        m.run_budget(&mut clocks);
        assert_eq!(m.cpu.reg(16), 1);
        assert_eq!(m.bus.read(SIO, Byte), Ok(0xff));
        assert_eq!(m.bus.read(SIO, Byte), Ok(0x41));
        assert_eq!(m.bus.read(GPU_CHCR, Word).unwrap() & BUSY, BUSY);
    }

    #[test]
    fn empty_self_link_keeps_field_timer_vblank_and_audio_running_until_reset() {
        const FIRST: u32 = 0x400;
        const CYCLE: u32 = FIRST + 16;
        const I_STAT: u32 = 0x1f80_1070;
        const TIMER1_COUNT: u32 = 0x1f80_1110;
        let mut file = File::program(&[0x2508_0001, 0x1000_fffe, 0]);
        let mut machine = Machine::load(&mut file).unwrap();
        let mut pixels = vec![0; MAX_PIXELS];
        for _ in 0..2 {
            let bus = &mut machine.bus;
            enable_gpu_list(bus);
            fill_node(bus, FIRST, CYCLE, 0xff, 0);
            bus.write(TIMER1_COUNT + 4, Half, 1 << 8).unwrap();
            start_list(bus, FIRST);

            let mut audio_total = 0;
            for field in 1u32..=8 {
                let self_link = CYCLE + 4 * (field & 1);
                machine.bus.write(CYCLE, Word, self_link).unwrap();
                machine.bus.write(CYCLE + 4, Word, self_link).unwrap();
                machine.bus.write(I_STAT, Half, 0).unwrap();
                assert_eq!(machine.bus.read(I_STAT, Half), Ok(0));
                let before = machine.cpu.reg(8);
                assert_eq!(machine.run_frame(), None);
                assert!(machine.cpu.reg(8) > before);
                assert_eq!(machine.bus.read(GPU_CHCR, Word).unwrap() & BUSY, BUSY);
                assert_eq!(machine.bus.read(GPU_MADR, Word), Ok(self_link));
                assert_eq!(machine.bus.read(TIMER1_COUNT, Half), Ok(263 * field));
                assert_eq!(machine.bus.read(I_STAT, Half), Ok(1));
                audio_total += machine.audio_frames() as u64;
                assert_eq!(audio_total, u64::from(field) * 44_100 * 23_933 / 1_431_818);
            }
            machine.scanout(pixels.as_mut_slice().try_into().unwrap());
            assert_eq!(pixels[0], 0x00ff_0000);
            machine.reset();
            assert_eq!(machine.audio_frames(), 0);
            assert_eq!(machine.bus.read(TIMER1_COUNT, Half), Ok(0));
            assert_eq!(machine.bus.read(I_STAT, Half), Ok(0));
            assert_eq!(machine.bus.read(GPU_CHCR, Word).unwrap() & BUSY, 0);
            assert_eq!(machine.bus.step_dma(), Ok(None));
        }
        assert_eq!(machine.run_frame(), None);
        assert!(machine.cpu.reg(8) > 0);
    }

    #[test]
    fn cpu_and_dma_polygons_charge_each_triangle_once_even_when_masked() {
        const GP0: u32 = GP1 - 4;
        const LIST: u32 = 0x400;
        const FIRST: u32 = 4 + 3 + 2 + 1;
        const SECOND: u32 = 4 * 4 - FIRST;
        // Each half walks seven rows above the area at 1.25 ticks, then
        // reads the destination for the mask check on four rows: 5.4 plus
        // 0.72 per pixel, at least 4.5. Gouraud setup adds 110.
        const FLAT: [u32; 2] = [38, 31];
        const GOURAUD: u32 = 110;
        let mut bus = Ps1Bus::new().unwrap();
        enable_gpu_list(&mut bus);
        let [a, b, c, d] = [0x0002_0002, 0x0002_0012, 0x0012_0002, 0x0012_0012];
        for word in [
            0xe300_0000 | (9 << 10) | 7,
            0xe400_0000 | (12 << 10) | 10,
            0xe600_0003,
            0x2800_00ff,
            a,
            b,
        ] {
            bus.write(GP0, Word, word).unwrap();
        }
        assert_eq!(bus.finish_gpu(), 0);
        bus.write(GP0, Word, c).unwrap();
        assert_eq!(bus.finish_gpu(), FLAT[0]);
        assert_eq!(bus.gpu.take_drawn(), FIRST);
        bus.write(GP0, Word, d).unwrap();
        assert_eq!(bus.finish_gpu(), FLAT[1]);
        assert_eq!(bus.gpu.take_drawn(), SECOND);
        assert_eq!(bus.finish_gpu(), 0);

        let packet = [0x38ff_ffff, a, 0, b, 0, c, 0, d];
        bus.write(LIST, Word, ((packet.len() as u32) << 24) | END)
            .unwrap();
        for (i, word) in packet.into_iter().enumerate() {
            bus.write(LIST + 4 + 4 * i as u32, Word, word).unwrap();
        }
        start_list(&mut bus, LIST);
        assert_eq!(bus.step_dma(), Ok(Some(9)));
        // Each word costs the DMA one tick; the GPU draws each triangle
        // on its own time.
        for _ in 0..6 {
            assert_eq!(bus.step_dma(), Ok(Some(1)));
        }
        assert_eq!(bus.finish_gpu(), FLAT[0] + GOURAUD);
        assert_eq!(bus.gpu.take_drawn(), FIRST);
        for _ in 6..packet.len() {
            assert_eq!(bus.step_dma(), Ok(Some(1)));
        }
        assert_eq!(bus.step_dma(), Ok(None));
        assert_eq!(bus.read(GPU_MADR, Word), Ok(END));
        assert_eq!(bus.finish_gpu(), FLAT[1] + GOURAUD);
        assert_eq!(bus.gpu.take_drawn(), SECOND);
        assert_eq!(bus.finish_gpu(), 0);
        for word in [0xc000_0000, 0x0009_0006, 0x0004_0006] {
            bus.write(GP0, Word, word).unwrap();
        }
        for _ in 0..4 {
            for pair in [0x801f_0000, 0x801f_801f, 0x0000_801f] {
                assert_eq!(bus.read(GP0, Word), Ok(pair));
            }
        }
    }

    const WARMUPS: u32 = 8;
    const REPETITIONS: u32 = 512;

    fn time_service(
        bus: &mut Ps1Bus,
        chcr: u32,
        expected_beats: u32,
        arm: impl Fn(&mut Ps1Bus),
    ) -> Duration {
        let mut total = Duration::ZERO;
        for run in 0..WARMUPS + REPETITIONS {
            arm(bus);
            let bus = std::hint::black_box(&mut *bus);
            let mut remaining = expected_beats;
            let mut ticks = 0u64;
            let start = Instant::now();
            for _ in 0..expected_beats * 4 {
                // The GPU draws during each step, and during each CPU turn,
                // counted here as one tick.
                if let Some(cost) = bus.step_dma().unwrap() {
                    ticks += u64::from(cost);
                    bus.advance_gpu(cost).unwrap();
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                } else {
                    bus.advance_gpu(1).unwrap();
                }
            }
            let _ = std::hint::black_box((ticks, &*bus));
            let elapsed = start.elapsed();
            assert_eq!(remaining, 0, "DMA stalled before servicing all beats");
            assert_eq!(bus.read(chcr, Word).unwrap() & BUSY, 0);
            if run >= WARMUPS {
                total += elapsed;
            }
        }
        total
    }

    const SPU_MADR: u32 = 0x1f80_10c0;
    const SPU_CHCR: u32 = SPU_MADR + 8;
    const SPU_TRANSFER_ADDRESS: u32 = 0x1f80_1da6;
    const SPUCNT: u32 = 0x1f80_1daa;
    const SPUSTAT: u32 = 0x1f80_1dae;

    /// One step of the machine loop without a CPU: a DMA word, or one idle
    /// tick. Returns the ticks it took.
    fn spu_tick(bus: &mut Ps1Bus) -> u32 {
        let cost = bus.step_dma().unwrap().unwrap_or(1);
        bus.io.advance_spu(cost);
        cost
    }

    /// Writes `count` words to sound RAM 0x1000 by DMA4, reads them back to
    /// `back`, and returns the clocks the console would spend. A read mode
    /// keeps prefetching from the transfer address, so, as software does,
    /// the address is set only while no transfer runs: after the write mode
    /// applies with an empty FIFO, and before the read mode.
    fn spu_round_trip(bus: &mut Ps1Bus, from: u32, back: u32, count: u32) -> u64 {
        let mut ticks = 0;
        for (control, madr, chcr) in [(0x8020, from, 0x0100_0201), (0x8030, back, 0x0100_0200)] {
            let reading = control == 0x8030;
            if reading {
                bus.write(SPU_TRANSFER_ADDRESS, Half, 0x200).unwrap();
            }
            bus.write(SPUCNT, Half, control).unwrap();
            // The SPU applies a mode at its next sample.
            while bus.read(SPUSTAT, Half).unwrap() & 0x3f != control & 0x3f {
                ticks += u64::from(spu_tick(bus));
            }
            if !reading {
                bus.write(SPU_TRANSFER_ADDRESS, Half, 0x200).unwrap();
            }
            bus.write(SPU_MADR, Word, madr).unwrap();
            bus.write(SPU_MADR + 4, Word, 0x0001_0000 | count).unwrap();
            bus.write(SPU_CHCR, Word, chcr).unwrap();
            // A write is done when sound RAM holds the last halfword.
            while bus.read(SPU_CHCR, Word).unwrap() & BUSY != 0
                || !reading && bus.read(SPUSTAT, Half).unwrap() & 0x400 != 0
            {
                ticks += u64::from(spu_tick(bus));
            }
        }
        ticks
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_dma_service_microbenchmark -- --ignored --nocapture"]
    fn desktop_dma_service_microbenchmark() {
        const TABLE: u32 = 0x4000;
        const ENTRIES: u32 = 4096;
        const HEAD: u32 = TABLE + 4 * (ENTRIES - 1);
        const LIST: u32 = 0x1000;
        const NODES: u32 = 256;
        let mut bus = Ps1Bus::new().unwrap();
        bus.write(DPCR, Word, 1 << 27).unwrap();
        let otc = time_service(&mut bus, OTC_CHCR, ENTRIES, |bus| {
            bus.ram_mut()[TABLE as usize..(TABLE + ENTRIES * 4) as usize].fill(0xa5);
            bus.write(OTC_MADR, Word, HEAD).unwrap();
            bus.write(OTC_MADR + 4, Word, ENTRIES).unwrap();
            bus.write(OTC_CHCR, Word, 0x1100_0002).unwrap();
        });

        enable_gpu_list(&mut bus);
        let address = |i: u32| LIST + 16 * ((17 * i) % NODES);
        for node in 0..NODES {
            let next = match node + 1 {
                NODES => END,
                i => address(i),
            };
            let color = if node & 1 == 0 { 0xff } else { 0xff00 };
            let origin = ((node / 16) << 16) | ((node % 16) * 16);
            fill_node(&mut bus, address(node), next, color, origin);
        }
        let gpu = time_service(&mut bus, GPU_CHCR, 4 * NODES, |bus| start_list(bus, LIST));

        // 64 bytes to sound RAM and back. Most of the time is the SPU's 24
        // clocks per halfword and the wait for each mode to apply, both
        // stepped one clock at a time as the machine loop does.
        const SPU_FROM: u32 = 0x8_0000;
        const SPU_BACK: u32 = 0x9_0000;
        const SPU_WORDS: u32 = 16;
        bus.write(DPCR, Word, 1 << 19).unwrap();
        // The SPU_DELAY DMA timing override software uses for SPU reads.
        bus.write(0x1f80_1014, Word, 0x2209_31e1).unwrap();
        bus.write(0x1f80_1dac, Half, 4).unwrap();
        let (mut spu, mut spu_ticks) = (Duration::ZERO, 0);
        for run in 0..WARMUPS + REPETITIONS {
            for i in 0..SPU_WORDS {
                let word = run.wrapping_mul(0x9e37_79b9) ^ i.wrapping_mul(0x0101_0101);
                bus.write(SPU_FROM + 4 * i, Word, word).unwrap();
                bus.write(SPU_BACK + 4 * i, Word, !word).unwrap();
            }
            let start = Instant::now();
            let ticks = spu_round_trip(
                std::hint::black_box(&mut bus),
                SPU_FROM,
                SPU_BACK,
                SPU_WORDS,
            );
            let elapsed = start.elapsed();
            for i in 0..SPU_WORDS {
                assert_eq!(
                    bus.read(SPU_BACK + 4 * i, Word),
                    bus.read(SPU_FROM + 4 * i, Word)
                );
            }
            if run >= WARMUPS {
                spu += elapsed;
                spu_ticks += ticks;
            }
        }

        for i in 0..ENTRIES {
            let at = TABLE + i * 4;
            assert_eq!(bus.read(at, Word), Ok(if i == 0 { END } else { at - 4 }));
        }
        assert_eq!(bus.read(GPU_MADR, Word), Ok(END));
        let mut pixels = vec![0; PIXELS];
        bus.gpu
            .scanout_reset(pixels.as_mut_slice().try_into().unwrap());
        for (i, tile) in pixels.as_chunks::<16>().0.iter().enumerate() {
            let color = if i >= NODES as usize {
                0
            } else if i & 1 == 0 {
                0x00ff_0000
            } else {
                0x0000_ff00
            };
            assert_eq!(tile, &[color; 16], "16-pixel tile {i}");
        }
        println!(
            "Desktop Ps1Bus DMA service on {}-{} (debug assertions: {}); {WARMUPS} warmups, {REPETITIONS} measured transfers per case. Host time only, not console or mobile timing.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions)
        );
        for (work, count, unit, elapsed) in [
            ("4096-entry OTC", ENTRIES, "entry", otc),
            (
                "256 linked GPU nodes (3 GP0 words, 16x1 fill each)",
                NODES,
                "node",
                gpu,
            ),
        ] {
            let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS * count);
            println!("{work}: {elapsed:?}, {ns:.2} ns/{unit}");
        }
        let ns = spu.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        let clocks = spu_ticks / u64::from(REPETITIONS);
        println!(
            "64-byte DMA4 sound RAM round trip: {spu:?}, {ns:.0} ns/round trip ({clocks} emulated clocks, {:.2} ns/clock)",
            ns / clocks as f64
        );
    }
}

mod cdrom {
    use crate::ps1::bus::Ps1Bus;
    use cpu_r3000a::Bus;
    use cpu_r3000a::Width::Byte;
    use std::time::Instant;

    const INDEX: u32 = 0x1f80_1800;

    /// One Getstat as a guest polls it: command, one clock per poll until
    /// INT3, read the stat byte, acknowledge. Returns the clocks it took.
    fn getstat(bus: &mut Ps1Bus) -> u32 {
        bus.write(INDEX, Byte, 0).unwrap();
        bus.write(INDEX + 1, Byte, 0x01).unwrap();
        bus.write(INDEX, Byte, 1).unwrap();
        let mut clocks = 0;
        while bus.read(INDEX + 3, Byte).unwrap() & 7 == 0 {
            bus.io.advance_cdrom(1).unwrap();
            clocks += 1;
        }
        assert_eq!(bus.read(INDEX + 1, Byte), Ok(0x10));
        bus.write(INDEX + 3, Byte, 0x1f).unwrap();
        clocks
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_cdrom_microbenchmark -- --ignored --nocapture"]
    fn desktop_cdrom_microbenchmark() {
        const WARMUPS: u32 = 8;
        const REPETITIONS: u32 = 512;
        let mut bus = Ps1Bus::new().unwrap();
        bus.write(INDEX, Byte, 1).unwrap();
        bus.write(INDEX + 2, Byte, 0x1f).unwrap();
        for _ in 0..WARMUPS {
            getstat(&mut bus);
        }
        let start = Instant::now();
        let mut clocks = 0u64;
        for _ in 0..REPETITIONS {
            clocks += u64::from(getstat(std::hint::black_box(&mut bus)));
        }
        let elapsed = start.elapsed();
        let per = clocks / u64::from(REPETITIONS);
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        println!(
            "Desktop CD controller Getstat round trip on {}-{} (debug assertions: {}): {REPETITIONS} round trips of {per} emulated clocks, polled one clock at a time; {ns:.0} host ns/round trip, {:.2} ns/clock. Host time only.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions),
            ns / per as f64
        );
    }
}

mod sio {
    use crate::ps1::bus::Ps1Bus;
    use cpu_r3000a::Bus;
    use cpu_r3000a::Width::{Byte, Half};
    use std::time::Instant;

    const SIO0: u32 = 0x1f80_1040;
    const I_STAT: u32 = 0x1f80_1070;

    /// One controller read as the kernel makes it, polled one clock at a
    /// time: for each byte, wait for RX, then for IRQ7 and the rising /ACK
    /// before acknowledging. `tx` holds the bytes after the address and
    /// command; the last gets no /ACK. Returns the bytes received and the
    /// clocks taken.
    fn poll<const N: usize>(bus: &mut Ps1Bus, tx: [u8; N]) -> ([u8; N], u32) {
        let mut clocks = 0;
        let mut tick = |bus: &mut Ps1Bus| {
            bus.io.advance_sio(1).unwrap();
            clocks += 1;
        };
        bus.write(SIO0 + 10, Half, 0x1003).unwrap();
        let mut rx = [0; N];
        for (k, tx) in tx.into_iter().enumerate() {
            bus.write(SIO0, Byte, u32::from(tx)).unwrap();
            while bus.read(SIO0 + 4, Half).unwrap() & 2 == 0 {
                tick(bus);
            }
            rx[k] = bus.read(SIO0, Byte).unwrap() as u8;
            if k == N - 1 {
                break;
            }
            while bus.read(I_STAT, Half).unwrap() & 0x80 == 0 {
                tick(bus);
            }
            while bus.read(SIO0 + 4, Half).unwrap() & 0x80 != 0 {
                tick(bus);
            }
            bus.write(I_STAT, Half, !0x80).unwrap();
            bus.write(SIO0 + 10, Half, 0x1013).unwrap();
        }
        bus.write(SIO0 + 10, Half, 0).unwrap();
        (rx, clocks)
    }

    /// One byte of a card command, polled one clock at a time: waits for
    /// RX, then, unless it is the last byte, for IRQ7 and the rising /ACK.
    fn exchange(bus: &mut Ps1Bus, tx: u8, ack: bool, clocks: &mut u32) -> u8 {
        bus.write(SIO0, Byte, u32::from(tx)).unwrap();
        let mut wait = |bus: &mut Ps1Bus, reg: u32, mask: u32, set: bool| {
            while (bus.read(reg, Half).unwrap() & mask != 0) != set {
                bus.io.advance_sio(1).unwrap();
                *clocks += 1;
            }
        };
        wait(bus, SIO0 + 4, 2, true);
        let rx = bus.read(SIO0, Byte).unwrap() as u8;
        if ack {
            wait(bus, I_STAT, 0x80, true);
            wait(bus, SIO0 + 4, 0x80, false);
            bus.write(I_STAT, Half, !0x80).unwrap();
            bus.write(SIO0 + 10, Half, 0x1013).unwrap();
        }
        rx
    }

    /// Writes `data` to sector 3Fh of card 1 and reads it back. Returns the
    /// clocks of the write and of the read.
    fn card_round_trip(bus: &mut Ps1Bus, data: &[u8; 128]) -> (u32, u32) {
        let (mut write, mut read) = (0, 0);
        bus.write(SIO0 + 10, Half, 0x1003).unwrap();
        for tx in [0x81, 0x57, 0, 0, 0, 0x3f] {
            exchange(bus, tx, true, &mut write);
        }
        let checksum = data.iter().fold(0x3f, |sum, byte| sum ^ byte);
        for &tx in data.iter().chain([&checksum, &0, &0]) {
            exchange(bus, tx, true, &mut write);
        }
        assert_eq!(exchange(bus, 0, false, &mut write), 0x47);
        bus.write(SIO0 + 10, Half, 0).unwrap();
        bus.write(SIO0 + 10, Half, 0x1003).unwrap();
        for tx in [0x81, 0x52, 0, 0, 0, 0x3f, 0, 0, 0, 0] {
            exchange(bus, tx, true, &mut read);
        }
        for &byte in data {
            assert_eq!(exchange(bus, 0, true, &mut read), byte);
        }
        assert_eq!(exchange(bus, 0, true, &mut read), checksum);
        assert_eq!(exchange(bus, 0, false, &mut read), 0x47);
        bus.write(SIO0 + 10, Half, 0).unwrap();
        (write, read)
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_card_microbenchmark -- --ignored --nocapture"]
    fn desktop_card_microbenchmark() {
        const WARMUPS: u32 = 2;
        const REPETITIONS: u32 = 64;
        let mut bus = Ps1Bus::new().unwrap();
        bus.write(SIO0 + 8, Half, 0x0d).unwrap();
        bus.write(SIO0 + 14, Half, 0x88).unwrap();
        let mut data: [u8; 128] = core::array::from_fn(|i| i as u8);
        for _ in 0..WARMUPS {
            card_round_trip(&mut bus, &data);
        }
        let start = Instant::now();
        let (mut write, mut read) = (0u64, 0u64);
        for k in 0..REPETITIONS {
            data[0] = k as u8;
            let (w, r) = card_round_trip(std::hint::black_box(&mut bus), &data);
            write += u64::from(w);
            read += u64::from(r);
        }
        let elapsed = start.elapsed();
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        let clocks = (write + read) / u64::from(REPETITIONS);
        println!(
            "Desktop memory card sector write + read on {}-{} (debug assertions: {}): {REPETITIONS} pairs of {} + {} emulated clocks, polled one clock at a time; {ns:.0} host ns/pair, {:.2} ns/clock. Host time only.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions),
            write / u64::from(REPETITIONS),
            read / u64::from(REPETITIONS),
            ns / clocks as f64
        );
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_sio_microbenchmark -- --ignored --nocapture"]
    fn desktop_sio_microbenchmark() {
        const WARMUPS: u32 = 8;
        const REPETITIONS: u32 = 512;
        let mut bus = Ps1Bus::new().unwrap();
        bus.write(SIO0 + 8, Half, 0x0d).unwrap();
        bus.write(SIO0 + 14, Half, 0x88).unwrap();
        bus.io.sio.set_pad(0, Some(0x4000));
        let read = [0x01, 0x42, 0, 0, 0];
        for _ in 0..WARMUPS {
            poll(&mut bus, read);
        }
        let start = Instant::now();
        let mut clocks = 0u64;
        for _ in 0..REPETITIONS {
            let (rx, taken) = poll(std::hint::black_box(&mut bus), read);
            assert_eq!(rx, [0xff, 0x41, 0x5a, 0xff, 0xbf]);
            clocks += u64::from(taken);
        }
        let elapsed = start.elapsed();
        let per = clocks / u64::from(REPETITIONS);
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        println!(
            "Desktop SIO0 digital-pad read on {}-{} (debug assertions: {}): {REPETITIONS} five-byte reads of {per} emulated clocks, polled one clock at a time; {ns:.0} host ns/read, {:.2} ns/clock. Host time only.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions),
            ns / per as f64
        );
    }

    #[test]
    #[ignore = "cargo test --release --locked --offline -p obelisk-core-psx desktop_dualshock_microbenchmark -- --ignored --nocapture"]
    fn desktop_dualshock_microbenchmark() {
        use crate::ps1::{Controller, Rumble};
        const WARMUPS: u32 = 8;
        const REPETITIONS: u32 = 512;
        let mut bus = Ps1Bus::new().unwrap();
        bus.write(SIO0 + 8, Half, 0x0d).unwrap();
        bus.write(SIO0 + 14, Half, 0x88).unwrap();
        bus.io
            .sio
            .set_controller(0, Some(Controller::DualShock { analog: true }));
        bus.io.sio.set_input(0, 0x4000, [0x00, 0x40, 0xc0, 0xff]);
        // An analog read that also runs the small motor by the one-motor
        // method.
        let read = [0x01, 0x42, 0, 0x40, 0x01, 0, 0, 0, 0];
        for _ in 0..WARMUPS {
            poll(&mut bus, read);
        }
        let start = Instant::now();
        let mut clocks = 0u64;
        for _ in 0..REPETITIONS {
            let (rx, taken) = poll(std::hint::black_box(&mut bus), read);
            assert_eq!(rx, [0xff, 0x73, 0x5a, 0xff, 0xbf, 0x00, 0x40, 0xc0, 0xff]);
            clocks += u64::from(taken);
        }
        let elapsed = start.elapsed();
        assert_eq!(
            bus.io.sio.rumble(0),
            Rumble {
                small: true,
                large: 0
            }
        );
        let per = clocks / u64::from(REPETITIONS);
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        println!(
            "Desktop SIO0 DualShock analog read on {}-{} (debug assertions: {}): {REPETITIONS} nine-byte reads of {per} emulated clocks, polled one clock at a time; {ns:.0} host ns/read, {:.2} ns/clock. Host time only.",
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(debug_assertions),
            ns / per as f64
        );
    }
}

#[test]
fn save_state_rejection_restores_live_memory_and_processor_state() {
    use crate::{
        Ports,
        playstation::{Session, state::SIZE},
        playstation_video::Output,
    };
    fn session(word: u32) -> std::sync::Arc<Session> {
        let machine = Machine::load(&mut File::program(&[word, 0x0800_4000, 0])).unwrap();
        Session::new(
            machine,
            false,
            None,
            Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        )
    }
    let first = session(0x2442_0001);
    let ports = Ports::default();
    let mut original = vec![0; SIZE];
    assert!(first.write_state(&mut original, ports));
    let other = session(0x2442_0002);
    assert!(!other.read_state(&original, ports));

    let mut bad = original.clone();
    bad[8] ^= 1;
    assert!(!first.read_state(&bad, ports));
    bad.clone_from(&original);
    bad[100] ^= 1;
    assert!(!first.read_state(&bad, ports));

    // A CRC-valid truncated payload forces the decoder to fail *after* writing RAM.
    bad.clone_from(&original);
    let len = u32::from_le_bytes(bad[12..16].try_into().unwrap()) - 1;
    bad[12..16].copy_from_slice(&len.to_le_bytes());
    let checksum =
        crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&bad[72..72 + len as usize]);
    bad[16..20].copy_from_slice(&checksum.to_le_bytes());
    let ram = first.ram().cast::<u8>();
    let card = first.card().cast::<u8>();
    unsafe {
        *ram.add(128) = 0xa5;
        *card.add(128) = 0x3c;
    }
    let mut before = vec![0; SIZE];
    assert!(first.write_state(&mut before, ports));
    assert!(!first.read_state(&bad, ports));
    assert!(first.write_state(&mut bad, ports));
    assert_eq!(before.as_slice(), bad.as_slice());
    assert!(first.read_state(&original, ports));
    assert_eq!(first.ram().cast::<u8>(), ram);
    assert_eq!(first.card().cast::<u8>(), card);
}

#[test]
fn scheduler_counts_omitted_periods_and_timer_reads_without_polluting_next_run() {
    let mut m = Machine::load(&mut File::program(&[
        0x1000_ffff,
        0, // repeat one branch and its delay slot
    ]))
    .unwrap();
    let mut work = super::CpuWork::default();
    assert_eq!(m.run_counted::<true>(&mut 512, &mut work), None);
    assert_eq!(work.ordinary, 512);
    assert_eq!(work.scheduler.period_attempts, 1);
    assert_eq!(work.scheduler.period_hits, 1);
    assert_eq!(work.scheduler.period_ticks, 510);
    assert_eq!(work.scheduler.deadline_exit, 1);
    assert_eq!(work.scheduler.turns, 1);

    let mut m = Machine::load(&mut File::program(&[
        0x3c08_bf80,
        0x9500_1104,
        0, // discarded LHU still clears timer mode flags
    ]))
    .unwrap();
    for traced in [true, false, true] {
        m.reset();
        let mut work = super::CpuWork::default();
        if traced {
            assert_eq!(m.run_counted::<true>(&mut 3, &mut work), None);
            assert_eq!(work.scheduler.mmio[4], 1);
            assert_eq!(work.scheduler.memory_exit, 1);
        } else {
            assert_eq!(m.run_budget(&mut 3), None);
        }
        assert!(m.bus.mmio_counts.is_none());
    }
}
