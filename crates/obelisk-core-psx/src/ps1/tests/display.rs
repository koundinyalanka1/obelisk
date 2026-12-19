//! Display modes through the machine: pictures, audio and rates per field.

use super::File;
use crate::devices::raster::{AUDIO_FRAME, MAX_FIELD};
use crate::ps1::{FIELD_RATE_DEN, FIELD_RATE_NUM, MAX_AUDIO_FRAMES, MAX_PIXELS, Machine, Picture};
use cpu_r3000a::{Bus, Width::Word};

const GP0: u32 = 0x1f80_1810;
const GP1: u32 = 0x1f80_1814;
const HALF_GPU_TICK: u64 = 225_792;

fn gp1(machine: &mut Machine, word: u32) {
    machine.bus.write(GP1, Word, word).unwrap();
}

fn upload(machine: &mut Machine, x: u32, y: u32, width: u32, halfwords: &[u16]) {
    let height = halfwords.len() as u32 / width;
    for word in [0xa000_0000, (y << 16) | x, (height << 16) | width] {
        machine.bus.write(GP0, Word, word).unwrap();
    }
    for pair in halfwords.chunks(2) {
        let word = u32::from(pair[0]) | (u32::from(pair[1]) << 16);
        machine.bus.write(GP0, Word, word).unwrap();
    }
}

fn xrgb(pixel: u16) -> u32 {
    let expand = |bits: u16| {
        let c = u32::from(bits & 31);
        (c << 3) | (c >> 2)
    };
    (expand(pixel) << 16) | (expand(pixel >> 5) << 8) | expand(pixel >> 10)
}

/// Runs one field and checks its audio against the total length of every
/// field so far.
struct Run {
    machine: Machine,
    out: Box<[u32; MAX_PIXELS]>,
    subticks: u64,
    frames: u64,
}

impl Run {
    fn field(&mut self, lines: u64, pal: bool) -> Picture {
        assert_eq!(self.machine.run_frame(), None);
        self.subticks += lines * if pal { 6_810 } else { 6_825 } * HALF_GPU_TICK;
        self.frames += self.machine.audio_frames() as u64;
        assert_eq!(self.frames, self.subticks / AUDIO_FRAME);
        self.out.fill(u32::MAX);
        let picture = self.machine.scanout(&mut self.out);
        assert_eq!(picture, self.machine.picture());
        let len = picture.width * picture.height;
        assert!(self.out[len..].iter().all(|&p| p == u32::MAX));
        picture
    }
}

#[test]
fn modes_take_effect_at_the_next_field_with_their_picture_audio_and_rate() {
    assert_eq!(MAX_AUDIO_FRAMES, 879);
    assert_eq!(MAX_FIELD.div_ceil(AUDIO_FRAME), 879);
    let mut file = File::program(&[0x1000_ffff, 0]);
    let machine = Machine::load(&mut file).unwrap();
    let mut run = Run {
        machine,
        out: vec![0; MAX_PIXELS].try_into().unwrap(),
        subticks: 0,
        frames: 0,
    };
    let ntsc = f64::from(FIELD_RATE_NUM) / f64::from(FIELD_RATE_DEN);
    let picture = |width, height, field_rate| Picture {
        width,
        height,
        field_rate,
    };

    // Eight 24-bit pixels from halfword 100 of rows 50 and 51; a 15-bit
    // pixel at the start of row 52.
    let bytes: Vec<u8> = (0..48u32).map(|k| (k * 37 + 5) as u8).collect();
    let halfwords: Vec<u16> = bytes
        .chunks(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    upload(&mut run.machine, 100, 50, 12, &halfwords);
    upload(&mut run.machine, 100, 52, 2, &[0x7c1f, 0x03e0]);
    let rgb = |i: usize| {
        let b = &bytes[3 * i..3 * i + 3];
        (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])
    };

    // Display disabled after reset: black at the reset size.
    assert_eq!(run.field(263, false), picture(256, 240, ntsc));
    assert!(run.out[..256 * 240].iter().all(|&p| p == 0));

    gp1(&mut run.machine, 0x0300_0000);
    gp1(&mut run.machine, 0x0500_0000 | (50 << 10) | 100);
    // 640 by 480 interlaced at 24 bits, written in this field: the field in
    // progress keeps the 15-bit 256 by 240 picture.
    gp1(&mut run.machine, 0x0800_0037);
    assert_eq!(run.field(263, false), picture(256, 240, ntsc));
    assert_eq!(run.out[0], xrgb(halfwords[0]));
    assert_eq!(run.out[2 * 256], xrgb(0x7c1f));

    let rate = 107_386_350.0 / (6_825.0 * 262.5);
    assert_eq!(run.field(262, false), picture(640, 480, rate));
    for row in 0..2 {
        for i in 0..8 {
            assert_eq!(
                run.out[row * 640 + i],
                rgb(8 * row + i),
                "row {row} pixel {i}"
            );
        }
    }
    // Row 52 read as 24 bits: the two halfwords give one pixel, red first.
    assert_eq!(run.out[2 * 640], 0x001f_7ce0);

    // PAL with the vertical range reaching past the field: 313 lines, and
    // the 15-bit pixels again. The long interlaced field runs first.
    gp1(&mut run.machine, 0x0800_0008);
    gp1(&mut run.machine, 0x0700_0000 | (1_000 << 10));
    assert_eq!(run.field(263, false), picture(640, 480, rate));
    let pal = 107_386_350.0 / (6_810.0 * 314.0);
    assert_eq!(run.field(314, true), picture(256, 313, pal));
    assert_eq!(run.out[0], xrgb(halfwords[0]));
    assert_eq!(run.out[2 * 256 + 1], xrgb(0x03e0));

    // An empty vertical range keeps the last size and shows black, as does
    // display disable.
    gp1(&mut run.machine, 0x0700_0000);
    assert_eq!(run.field(314, true), picture(256, 313, pal));
    assert_eq!(run.field(314, true), picture(256, 313, pal));
    assert!(run.out[..256 * 313].iter().all(|&p| p == 0));
    gp1(&mut run.machine, 0x0700_0000 | (256 << 10) | 16);
    gp1(&mut run.machine, 0x0300_0001);
    run.field(314, true);
    assert_eq!(run.field(314, true), picture(256, 240, pal));
    assert!(run.out[..256 * 240].iter().all(|&p| p == 0));

    // Reset returns to NTSC and its audio sequence.
    run.machine.reset();
    assert_eq!(run.machine.picture(), picture(256, 240, ntsc));
    (run.subticks, run.frames) = (0, 0);
    for _ in 0..4 {
        assert_eq!(run.field(263, false), picture(256, 240, ntsc));
    }
}

#[test]
fn gp1_reset_restores_the_reset_mode_at_the_next_field() {
    let mut file = File::program(&[0x1000_ffff, 0]);
    let mut machine = Machine::load(&mut file).unwrap();
    let mut out: Box<[u32; MAX_PIXELS]> = vec![0; MAX_PIXELS].try_into().unwrap();
    gp1(&mut machine, 0x0800_0002);
    gp1(&mut machine, 0x0600_0000 | (0xa00 << 12) | 0x280);
    machine.run_frame();
    machine.run_frame();
    // (0xa00 - 0x280) / 5 + 2 = 386 dots, rounded down to 384.
    assert_eq!(machine.scanout(&mut out).width, 384);
    assert_eq!(
        machine.bus.read(GP1, Word).unwrap() & 0x007f_0000,
        0x0004_0000
    );
    gp1(&mut machine, 0);
    assert_eq!(machine.bus.read(GP1, Word).unwrap() & 0x007f_0000, 0);
    machine.run_frame();
    assert_eq!(machine.scanout(&mut out).width, 384);
    machine.run_frame();
    assert_eq!(machine.scanout(&mut out).width, 256);
}

#[cfg(not(debug_assertions))]
#[test]
#[ignore = "host display-mode microbenchmark"]
fn desktop_display_microbenchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    let machine = |mode: u32| {
        let mut file = File::program(&[0x1000_ffff, 0]);
        let mut machine = Machine::load(&mut file).unwrap();
        gp1(&mut machine, 0x0300_0000);
        gp1(&mut machine, mode);
        for _ in 0..4 {
            machine.run_frame();
        }
        machine
    };

    // Whole fields of a guest spinning on one branch: CPU steps, raster
    // edges and the audio quota, without scanout.
    const FIELDS: u32 = 120;
    for (name, mode) in [("NTSC 256x240", 0x0800_0000), ("PAL 480i", 0x0800_002c)] {
        let mut machine = machine(mode);
        let start = Instant::now();
        for _ in 0..FIELDS {
            black_box(machine.run_frame());
        }
        let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(FIELDS);
        println!("{name} idle field: {us:.1} host us/field ({FIELDS} fields)");
    }

    // Scanout of a whole 640x480 picture into the frontend buffer.
    const FRAMES: u32 = 400;
    let mut out: Box<[u32; MAX_PIXELS]> = vec![0; MAX_PIXELS].try_into().unwrap();
    for (name, mode) in [
        ("640x480i 15-bit", 0x0800_0027),
        ("640x480i 24-bit", 0x0800_0037),
    ] {
        let mut machine = machine(mode);
        upload(&mut machine, 0, 0, 4, &[0x1234, 0x8765, 0xfedc, 0x0f0f]);
        let picture = machine.scanout(&mut out);
        assert_eq!((picture.width, picture.height), (640, 480));
        let start = Instant::now();
        for _ in 0..FRAMES {
            black_box(machine.scanout(black_box(&mut out)));
        }
        let elapsed = start.elapsed().as_secs_f64();
        let pixels = f64::from(FRAMES) * 640.0 * 480.0;
        println!(
            "{name} scanout: {:.1} host us/frame, {:.2} host ns/pixel ({FRAMES} frames)",
            elapsed * 1e6 / f64::from(FRAMES),
            elapsed * 1e9 / pixels
        );
    }
}

#[test]
fn interlaced_quad_started_in_vblank_keeps_its_rows_across_line_zero() {
    let mut file = File::program(&[0x1000_ffff, 0]);
    let mut m = Machine::load(&mut file).unwrap();
    gp1(&mut m, 0x0800_0027);
    gp1(&mut m, 0x0300_0000);
    // Leave the last six scanlines for blanking. Both triangles of a
    // screen-sized quad take much longer than that.
    gp1(&mut m, 0x0700_0000 | (256 << 10) | 16);
    assert_eq!(m.run_frame(), None);
    for cmd in [0xe300_0000, 0xe400_0000 | (479 << 10) | 639, 0xe100_0000] {
        m.bus.write(GP0, Word, cmd).unwrap();
    }
    let field = m.begin_field().unwrap() as u32;
    let (before, odd) = m.bus.io.timing.drawing_field_edge(field).unwrap();
    assert!(!odd);
    m.advance_time(before - 3);
    m.advance_time(3);
    assert_eq!(m.bus.io.timing.drawing_field_edge(1), Some((0, false)));
    m.advance_time(1);
    // GPUSTAT.13 has not switched to the long field yet.
    assert_eq!(m.bus.read(GP1, Word).unwrap() & (1 << 13), 0);
    for cmd in [0x2800_00ff, 0, 640, 480 << 16, (480 << 16) | 640] {
        m.bus.write(GP0, Word, cmd).unwrap();
    }
    m.advance_time(field - before - 1);
    assert!(m.bus.gpu.busy());
    m.begin_field().unwrap();
    m.bus.finish_gpu();
    let (vram, _) = m.scanout_source();
    for y in 0..480 {
        let row = &vram[y * 1024..y * 1024 + 640];
        assert!(
            row.iter().all(|&c| c == if y % 2 == 0 { 0 } else { 31 }),
            "row {y}"
        );
    }
}

#[test]
fn interlaced_scanout_reconstructs_only_the_opposite_field_inside_the_window() {
    let mut file = File::program(&[0x1000_ffff, 0]);
    let mut m = Machine::load(&mut file).unwrap();
    let mut out: Box<[u32; MAX_PIXELS]> = vec![0; MAX_PIXELS].try_into().unwrap();
    gp1(&mut m, 0x0300_0000);
    gp1(&mut m, 0x0800_0027);
    gp1(&mut m, 0x0500_0000 | (511 << 10) | 1023);
    gp1(&mut m, 0x0700_0000 | (18 << 10) | 16);
    // The two screen columns wrap horizontally, and row 1 wraps vertically.
    upload(
        &mut m,
        1023,
        511,
        2,
        &[31, 31, 0x3e0, 0x3e0, 0x7c00, 0x7c00, 0x7fff, 0x7fff],
    );
    m.bus.finish_gpu();
    let rows = |out: &[u32]| {
        [0, 1, 2, 3].map(|i| {
            assert_eq!(out[i * 640], out[i * 640 + 1]);
            out[i * 640]
        })
    };
    m.run_frame();
    m.run_frame();
    assert_eq!(m.scanout(&mut out).height, 4);
    assert_eq!(rows(&out[..]), [0xff0000, 0x800080, 0x0000ff, 0x0000ff]);
    m.run_frame();
    m.scanout(&mut out);
    assert_eq!(rows(&out[..]), [0x00ff00, 0x00ff00, 0x80ff80, 0xffffff]);
    // E1 permits full-frame drawing. All uploaded rows must still exist.
    m.bus.write(GP0, Word, 0xe100_0400).unwrap();
    m.scanout(&mut out);
    assert_eq!(rows(&out[..]), [0xff0000, 0x00ff00, 0x0000ff, 0xffffff]);
}
