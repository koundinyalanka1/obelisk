use obelisk_media::{MediaError, MediaResult, ReadAt};

use super::{Halt, LoadError, Machine, PIXELS, RAM_SIZE};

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
    let event = Some(Halt::Unsupported { pc: 0x8000_00a0 });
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
        (0x4000, 0x4a00_003b, Halt::Unsupported { pc }),    // undocumented command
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
fn timer_expiring_during_a_fill_vectors_before_the_next_guest_store() {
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
    for (i, word) in [0x401a_7000u32, 0, 0xac1a_0104, 0x0000_000d]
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
            pc: 0x8000_008c,
            code: 9
        })
    );
    assert_eq!(machine.bus.read(0x100, Width::Word), Ok(0));
    assert_eq!(machine.bus.read(0x104, Width::Word), Ok(ENTRY + 16));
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
fn gpu_fill_debt_reduces_the_next_frame_and_is_cleared_on_reset() {
    let mut file = File::program(&[
        0x3c08_1f80,
        0x3c09_0200,
        0x3529_00ff,
        0x3c0a_01ff,
        0x354a_03ff,
        0x3c0c_0300,
        0xad0c_1814,
        0x240d_0004,
        0x256b_0001,
        0xad09_1810,
        0xad00_1810,
        0x156d_fffc,
        0xad0a_1810,
        0x0000_000d,
    ]);
    let mut machine = Machine::load(&mut file).unwrap();
    let mut out = [0; PIXELS];
    use cpu_r3000a::{Bus, Width};
    let loop_cost = 5 + 1024 * 511;
    let wall_ticks = |fields: u64| (33_868_800 * 23_933 * fields).div_ceil(1_431_818);
    for _ in 0..2 {
        machine.bus.write(0x1f80_1114, Width::Half, 1 << 8).unwrap();
        machine.scanout(&mut out);
        assert!(out.iter().all(|&p| p == 0));
        assert_eq!(machine.run_frame(), None);
        assert_eq!(machine.cpu.reg(11), 2);
        assert_eq!(machine.overrun, 8 + 2 * loop_cost - wall_ticks(1));
        assert_eq!(machine.bus.read(0x1f80_1110, Width::Word), Ok(263));
        machine.scanout(&mut out);
        assert!(out.iter().all(|&p| p == 0x00ff_0000));
        assert_eq!(machine.run_frame(), None);
        assert_eq!(machine.cpu.reg(11), 3);
        assert_eq!(machine.overrun, 8 + 3 * loop_cost - wall_ticks(2));
        assert_eq!(machine.bus.read(0x1f80_1110, Width::Word), Ok(526));
        machine.reset();
    }
}

mod polygon_bench {
    use crate::gpu::Gpu;
    use crate::{HEIGHT, PIXELS, WIDTH};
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
            .map(|&word| gpu.write_gp0(word).unwrap())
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
    #[ignore = "cargo test --release --locked --offline -p ps1-core desktop_polygon_microbenchmark -- --ignored --nocapture"]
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
            gpu.scanout(pixels.as_mut_slice().try_into().unwrap());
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
    #[ignore = "cargo test --release --locked --offline -p ps1-core desktop_texture_microbenchmark -- --ignored --nocapture"]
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
                assert_eq!(gpu.write_gp0(word).unwrap(), 0);
            }
            for _ in 0..WARMUPS {
                assert_eq!(submit(&mut gpu, &primer), TEXELS);
            }

            let mut elapsed = Duration::ZERO;
            for _ in 0..REPETITIONS {
                if cold {
                    assert_eq!(gpu.write_gp0(0x0100_0000).unwrap(), 0);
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
    use super::{File, Machine, PIXELS};
    use crate::bus::Ps1Bus;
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
    fn empty_self_link_keeps_field_timer_vblank_and_audio_running_until_reset() {
        const FIRST: u32 = 0x400;
        const CYCLE: u32 = FIRST + 16;
        const I_STAT: u32 = 0x1f80_1070;
        const TIMER1_COUNT: u32 = 0x1f80_1110;
        let mut file = File::program(&[0x2508_0001, 0x1000_fffe, 0]);
        let mut machine = Machine::load(&mut file).unwrap();
        let mut pixels = vec![0; PIXELS];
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
    fn cpu_and_dma_charge_polygon_coverage_once_even_when_the_destination_is_masked() {
        const GP0: u32 = GP1 - 4;
        const LIST: u32 = 0x400;
        const FIRST: u32 = 4 + 3 + 2 + 1;
        const SECOND: u32 = 4 * 4 - FIRST;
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
        assert_eq!(bus.take_extra_ticks(), 0);
        bus.write(GP0, Word, c).unwrap();
        assert_eq!(bus.take_extra_ticks(), FIRST);
        bus.write(GP0, Word, d).unwrap();
        assert_eq!(bus.take_extra_ticks(), SECOND);
        assert_eq!(bus.take_extra_ticks(), 0);

        let packet = [0x38ff_ffff, a, 0, b, 0, c, 0, d];
        bus.write(LIST, Word, ((packet.len() as u32) << 24) | END)
            .unwrap();
        for (i, word) in packet.into_iter().enumerate() {
            bus.write(LIST + 4 + 4 * i as u32, Word, word).unwrap();
        }
        start_list(&mut bus, LIST);
        assert_eq!(bus.step_dma(), Ok(Some(9)));
        for cost in [1, 1, 1, 1, 1, 1 + FIRST, 1, 1 + SECOND] {
            assert_eq!(bus.step_dma(), Ok(Some(cost)));
        }
        assert_eq!(bus.step_dma(), Ok(None));
        assert_eq!(bus.read(GPU_MADR, Word), Ok(END));
        assert_eq!(bus.take_extra_ticks(), 0);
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
                if let Some(cost) = bus.step_dma().unwrap() {
                    ticks += u64::from(cost);
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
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

    #[test]
    #[ignore = "cargo test --release --locked --offline -p ps1-core desktop_dma_service_microbenchmark -- --ignored --nocapture"]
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

        for i in 0..ENTRIES {
            let at = TABLE + i * 4;
            assert_eq!(bus.read(at, Word), Ok(if i == 0 { END } else { at - 4 }));
        }
        assert_eq!(bus.read(GPU_MADR, Word), Ok(END));
        let mut pixels = vec![0; PIXELS];
        bus.scanout(pixels.as_mut_slice().try_into().unwrap());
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
    }
}
