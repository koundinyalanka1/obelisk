use super::*;

fn xy(x: u32, y: u32) -> u32 {
    (y << 16) | x
}

/// A GP0 opcode the decoder still rejects. Reset tests write it to show that
/// the parser decodes a new command rather than consuming a parameter.
const UNSUPPORTED_GP0: u32 = 0x0300_0000;
/// GP1(20h) is undocumented and still rejected.
const UNSUPPORTED_GP1: u32 = 0x2000_0000;

fn fill(gpu: &mut Gpu, bgr: u32, origin: u32, size: u32) -> u32 {
    assert_eq!(gpu.write_now(0x0200_0000 | bgr), Ok(0));
    assert_eq!(gpu.write_now(origin), Ok(0));
    gpu.write_now(size).unwrap()
}

fn image(gpu: &mut Gpu, command: u32, origin: u32, size: u32) {
    for word in [command, origin, size] {
        assert_eq!(gpu.write_now(word), Ok(0));
    }
}

fn frame() -> Box<[u32; PIXELS]> {
    vec![u32::MAX; PIXELS]
        .into_boxed_slice()
        .try_into()
        .unwrap()
}

#[test]
fn a_clipped_palette_read_waits_only_for_intersecting_in_flight_tiles() {
    const PIXEL: usize = 300 * 1024;
    struct DelayedDraw(bool);
    impl Rasterizer for DelayedDraw {
        fn uses_batch_cache(&self) -> bool {
            true
        }
        fn execute(&mut self, _: &mut [u16], _: &mut Batch) -> bool {
            panic!("expected a grouped draw")
        }
        fn enqueue(&mut self, _: &mut [u16], batch: &mut Batch) -> Option<core::ops::Range<usize>> {
            assert!(!self.0);
            self.0 = true;
            batch.written()
        }
        fn resolve(&mut self, vram: &mut [u16], written: core::ops::Range<usize>) -> bool {
            assert!(self.0 && written.contains(&PIXEL));
            vram[PIXEL] = 0x1234;
            self.0 = false;
            true
        }
    }
    let mut gpu = Gpu::new().unwrap();
    gpu.set_renderer(Box::new(DelayedDraw(false)));
    let render = &mut gpu.render;
    render.batch.begin(raster::DRAW, 0, 0);
    render.batch.push(raster::Span::new(PIXEL, 1));
    render.submit(&mut gpu.vram);
    render.finish_group(&mut gpu.vram);
    render.drain(&mut gpu.vram);
    for row in [50, 300] {
        render.batch.begin(raster::DRAW, 1 << 7, 0);
        render.batch.flags = raster::TEXTURED;
        render.batch.clut = row << 6;
        render.submit(&mut gpu.vram);
        assert_eq!(render.in_flight.is_some(), row == 50);
        assert_eq!(gpu.vram[PIXEL], if row == 50 { 0 } else { 0x1234 });
    }
    assert_eq!(render.batch.palette_entries, 256);
    assert!(!render.batch.needs_palette());
}

#[test]
fn grouped_draws_preserve_order_at_readback_masked_upload_and_capacity() {
    let mut gpu = Gpu::new().unwrap();
    gpu.set_renderer(Box::<raster::Reference>::default());
    gpu.write_now(0xe400_0000 | (31 << 10) | 31).unwrap();
    let dot = |gpu: &mut Gpu, pos: u32, color: u32| {
        gpu.write_now(0x6800_0000 | color).unwrap();
        gpu.write_now(pos).unwrap();
    };
    dot(&mut gpu, 0, 0xff);
    dot(&mut gpu, 1, 0xff00);
    assert_eq!(gpu.render.queued.as_ref().unwrap().count, 2);
    image(&mut gpu, 0xc000_0000, 0, xy(2, 1));
    assert_eq!(gpu.read_gp0(), Ok(0x03e0_001f));

    gpu.write_now(0xe600_0001).unwrap();
    dot(&mut gpu, 1, 0xff0000); // Set the destination mask before the CPU upload.
    gpu.write_now(0xe600_0002).unwrap();
    upload_row(&mut gpu, 0, 0, &[0x1111, 0x2222]);
    assert_eq!(&gpu.vram[..2], &[0x1111, 0xfc00]);

    gpu.write_now(0xe600_0000).unwrap();
    let capacity = gpu.render.queued.as_ref().unwrap().rows.len();
    for i in 0..=capacity {
        dot(&mut gpu, 0, if i == capacity { 0xff } else { 0xff00 });
    }
    assert_eq!(gpu.vram[0], 0x03e0);
    assert_eq!(gpu.render.queued.as_ref().unwrap().count, 1);
    gpu.finish_draws().unwrap();
    assert_eq!(gpu.vram[0], 0x001f);
    dot(&mut gpu, 0, 0xff);
    gpu.reset(Video::RESET);
    gpu.finish_draws().unwrap();
    assert_eq!(gpu.vram[0], 0);
}

#[test]
fn fill_masks_and_rounds_coordinates_then_wraps_on_each_axis_independently() {
    let mut gpu = Gpu::new().unwrap();
    gpu.vram.fill(0xffff);
    let work = fill(&mut gpu, 0xe5_96_7d, u32::MAX, xy(0xfc11, 0xfe02));
    assert_eq!(work, 32 * 2);
    for (y, row) in gpu.vram.as_chunks::<VRAM_WIDTH>().0.iter().enumerate() {
        if y == 0 || y == 511 {
            assert_eq!(&row[..16], &[0x724f; 16]);
            assert!(row[16..1008].iter().all(|&p| p == 0xffff));
            assert_eq!(&row[1008..], &[0x724f; 16]);
        } else {
            assert!(row.iter().all(|&p| p == 0xffff));
        }
    }
}

#[test]
fn zero_fill_dimensions_are_empty_and_only_rounding_can_request_a_full_row() {
    let mut gpu = Gpu::new().unwrap();
    for size in [0, xy(0, 511), xy(1024, 511), xy(1023, 512), xy(1023, 0)] {
        assert_eq!(fill(&mut gpu, 0xff_ff_ff, 0, size), 0);
    }
    assert!(gpu.vram.iter().all(|&p| p == 0));
    assert_eq!(
        fill(&mut gpu, 0xff_ff_ff, xy(288, 2), xy(0x3f1, 511)),
        1024 * 511
    );
    for (y, row) in gpu.vram.as_chunks::<VRAM_WIDTH>().0.iter().enumerate() {
        let expected = if y == 1 { 0 } else { 0x7fff };
        assert!(row.iter().all(|&p| p == expected));
    }
}

#[test]
fn scanout_uses_display_mask_origin_and_replicated_channels_across_both_edges() {
    let mut gpu = Gpu::new().unwrap();
    for (bgr, x, y) in [
        (0x00_00_ff, 1008, 511),
        (0x00_ff_00, 0, 511),
        (0xff_00_00, 1008, 0),
        (0xe5_96_7d, 0, 0),
    ] {
        assert_eq!(fill(&mut gpu, bgr, xy(x, y), xy(1, 1)), 16);
    }
    gpu.write_gp1(0x0500_0000 | (511 << 10) | 1022).unwrap();
    let mut out = frame();
    gpu.scanout_reset(&mut out);
    assert!(out.iter().all(|&p| p == 0));
    gpu.write_gp1(0x0300_0000).unwrap();
    gpu.scanout_reset(&mut out);
    for (row, end, wrap) in [(0, 0x00ff_0000, 0x0000_ff00), (1, 0x0000_00ff, 0x007b_94e7)] {
        let start = WIDTH * row;
        assert_eq!(&out[start..start + 2], &[end; 2]);
        assert_eq!(&out[start + 2..start + 18], &[wrap; 16]);
        assert!(out[start + 18..start + WIDTH].iter().all(|&p| p == 0));
    }
    assert!(out[2 * WIDTH..].iter().all(|&p| p == 0));
    gpu.write_gp1(0x0300_0001).unwrap();
    gpu.scanout_reset(&mut out);
    assert!(out.iter().all(|&p| p == 0));
}

#[test]
fn partial_packets_do_not_draw_and_fifo_reset_preserves_vram_and_display_state() {
    let mut gpu = Gpu::new().unwrap();
    fill(&mut gpu, 0x00_00_ff, xy(32, 18), xy(1, 1));
    gpu.write_gp1(0x0500_0000 | (18 << 10) | 32).unwrap();
    gpu.write_gp1(0x0300_0000).unwrap();
    let mut out = frame();
    for has_origin in [false, true] {
        assert_eq!(gpu.write_now(0x02ff_0000), Ok(0));
        if has_origin {
            assert_eq!(gpu.write_now(xy(32, 18)), Ok(0));
        }
        assert_eq!(gpu.status(), 0x1000_2000);
        gpu.scanout_reset(&mut out);
        assert_eq!(out[0], 0x00ff_0000);
        gpu.write_gp1(0x0100_0000).unwrap();
        assert_eq!(gpu.status(), 0x1400_2000);
        assert_eq!(gpu.write_now(u32::MAX), Err(BusFault::Unsupported));
        gpu.scanout_reset(&mut out);
        assert_eq!(out[0], 0x00ff_0000);
    }
}

#[test]
fn gpu_reset_drops_pending_packet_and_display_registers_without_clearing_vram() {
    let mut gpu = Gpu::new().unwrap();
    let backing = gpu.vram.as_ptr();
    fill(&mut gpu, 0x00_ff_00, 0, xy(1, 1));
    gpu.write_gp1(0x0300_0000).unwrap();
    gpu.write_gp1(0x0500_0040).unwrap();
    gpu.write_now(0x0200_00ff).unwrap();
    gpu.write_now(0).unwrap();
    gpu.write_gp1(0).unwrap();
    assert_eq!(gpu.status(), 0x1480_2000);
    assert_eq!(gpu.write_now(UNSUPPORTED_GP0), Err(BusFault::Unsupported));
    let mut out = frame();
    gpu.scanout_reset(&mut out);
    assert!(out.iter().all(|&p| p == 0));
    gpu.write_gp1(0x0300_0000).unwrap();
    gpu.scanout_reset(&mut out);
    assert_eq!(out[0], 0x0000_ff00);
    gpu.reset(crate::devices::raster::Video::RESET);
    assert_eq!(gpu.vram.as_ptr(), backing);
    assert!(gpu.vram.iter().all(|&p| p == 0));
    assert_eq!(gpu.status(), 0x1480_2000);
}

#[test]
fn unknown_packets_and_the_v1_reverse_flag_are_rejected_without_state_changes() {
    let mut gpu = Gpu::new().unwrap();
    // No capture covers these; every other opcode has a decoder and its own tests.
    for opcode in [0x03].into_iter().chain(0xf0..=0xff) {
        assert_eq!(gpu.write_now(opcode << 24), Err(BusFault::Unsupported));
        assert_eq!(gpu.status(), 0x1480_2000);
    }
    assert_eq!(gpu.write_gp1(0x0800_0000), Ok(()));
    assert_eq!(gpu.write_now(0x0200_00ff), Ok(0));
    assert_eq!(gpu.write_gp1(0x0800_0080), Err(BusFault::Unsupported));
    assert_eq!(gpu.write_gp1(0x0800_00ff), Err(BusFault::Unsupported));
    assert_eq!(gpu.video(), Video::RESET);
    // Texture disable, undocumented commands and their bit 6-7 mirrors.
    for opcode in [0x0b, 0x20, 0x3f, 0x4b, 0xff] {
        assert_eq!(gpu.write_gp1(opcode << 24), Err(BusFault::Unsupported));
    }
    assert_eq!(gpu.write_now(0), Ok(0));
    assert_eq!(gpu.write_now(xy(1, 1)), Ok(16));
    assert_eq!(gpu.vram[0], 0x001f);
    assert_eq!(gpu.status(), 0x1480_2000);
}

#[test]
fn image_upload_packs_across_odd_rows_wraps_both_axes_and_discards_final_padding() {
    let mut gpu = Gpu::new().unwrap();
    gpu.vram.fill(0x5555);
    image(
        &mut gpu,
        0xbfff_ffff,
        xy(0xfffe, 0xffff),
        xy(0xfc03, 0xfe03),
    );
    for word in [
        0xc002_8001,
        0x0404_0003,
        0x6006_bfbf,
        0xa008_0007,
        0xbeef_0009,
    ] {
        gpu.write_now(word).unwrap();
    }
    assert_eq!(gpu.write_now(0x00ff_ffff), Ok(0));
    for (y, row) in gpu.vram.as_chunks::<VRAM_WIDTH>().0.iter().enumerate() {
        let [a, b, c] = match y {
            511 => [0x8001, 0xc002, 0x0003],
            0 => [0x0404, 0xbfbf, 0x6006],
            1 => [0x0007, 0xa008, 0x0009],
            _ => [0x5555; 3],
        };
        assert_eq!(&row[1022..], &[a, b]);
        assert_eq!(row[0], c);
        assert!(row[1..1022].iter().all(|&p| p == 0x5555));
    }
}

#[test]
fn image_readback_packs_across_rows_and_pads_from_the_right_on_the_same_row() {
    let mut gpu = Gpu::new().unwrap();
    for (y, first) in [(511, 1), (0, 4), (1, 7)] {
        let base = y * VRAM_WIDTH;
        gpu.vram[base + 1022] = first;
        gpu.vram[base + 1023] = first + 1;
        gpu.vram[base] = first + 2;
    }
    gpu.vram[VRAM_WIDTH + 1] = 0x8bad;
    image(
        &mut gpu,
        0xdfff_ffff,
        xy(0xfffe, 0xffff),
        xy(0xfc03, 0xfe03),
    );
    for word in [
        0x0002_0001,
        0x0004_0003,
        0x0006_0005,
        0x0008_0007,
        0x8bad_0009,
    ] {
        assert_eq!(gpu.read_gp0(), Ok(word));
    }
    // Each transfer ends on its last word, which GPUREAD then repeats.
    assert_eq!(gpu.status() & READ_READY, 0);
    assert_eq!(gpu.read_gp0(), Ok(0x8bad_0009));
    image(&mut gpu, 0xc000_0000, xy(1023, 511), xy(1, 1));
    assert_eq!(gpu.read_gp0(), Ok(0x0003_0002));
    assert_eq!(gpu.status() & READ_READY, 0);
    assert_eq!(gpu.read_gp0(), Ok(0x0003_0002));
}

#[test]
fn zero_image_dimensions_encode_full_spans_on_each_axis() {
    let mut gpu = Gpu::new().unwrap();
    for (size, pixels) in [(xy(0, 1), 1024), (xy(1, 0), 512), (0, 1024 * 512)] {
        gpu.vram.fill(0);
        image(&mut gpu, 0xa000_0000, xy(1023, 511), size);
        for _ in 0..pixels / 2 {
            gpu.write_now(0x8754_7654).unwrap();
        }
        assert_eq!(gpu.vram.iter().filter(|&&p| p != 0).count(), pixels);
        image(&mut gpu, 0xc000_0000, xy(1023, 511), size);
        for _ in 0..pixels / 2 {
            assert_eq!(gpu.read_gp0(), Ok(0x8754_7654));
        }
        assert_eq!(gpu.status() & READ_READY, 0);
    }
}

fn check_ports(gpu: &mut Gpu, ports: u32) {
    for direction in 0..4 {
        gpu.write_gp1(0x04ff_fffc | direction).unwrap();
        let from_ram = matches!(direction, 1 | 2) && ports & (1 << 28) != 0;
        let to_ram = direction == 3 && ports & (1 << 27) != 0;
        let request = u32::from(from_ram || to_ram) << 25;
        assert_eq!(
            gpu.status() & 0x7e00_0000,
            (direction << 29) | ports | request
        );
        assert_eq!(gpu.dma_ready(true), from_ram);
        assert_eq!(gpu.dma_ready(false), to_ram);
    }
}

#[test]
fn dma_request_tracks_direction_and_ports_across_partial_packets_and_payloads() {
    let mut gpu = Gpu::new().unwrap();
    let idle = (1 << 26) | (1 << 28);
    let writable = 1 << 28;
    // Bit 28 reports an empty FIFO, which it also is during a readback
    // (05SDR in every direction, 10GXF).
    let readable = (1 << 27) | (1 << 28);
    check_ports(&mut gpu, idle);
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    for word in [0xa000_0000, 0, xy(3, 1), 0x0002_0001] {
        gpu.write_now(word).unwrap();
        check_ports(&mut gpu, writable);
        assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    }
    gpu.write_now(0xabcd_0003).unwrap();
    check_ports(&mut gpu, idle);
    for word in [0xc000_0000, 0] {
        gpu.write_now(word).unwrap();
        check_ports(&mut gpu, writable);
    }
    gpu.write_now(xy(3, 1)).unwrap();
    check_ports(&mut gpu, readable);
    assert_eq!(gpu.write_now(0), Err(BusFault::Unsupported));
    gpu.write_gp1(0x0400_0000).unwrap();
    assert_eq!(gpu.read_gp0(), Ok(0x0002_0001));
    check_ports(&mut gpu, readable);
    gpu.write_gp1(0x0400_0002).unwrap();
    assert_eq!(gpu.read_gp0(), Ok(0x0000_0003));
    check_ports(&mut gpu, idle);
}

#[test]
fn upload_applies_each_mask_setting_per_pixel_but_fill_ignores_the_masks() {
    let mut gpu = Gpu::new().unwrap();
    for (mask, expected) in [
        (0, [0x0011, 0x0012, 0x8013, 0x0014]),
        (1, [0x8011, 0x8012, 0x8013, 0x8014]),
        (2, [0x8001, 0x8002, 0x8013, 0x0014]),
        (3, [0x8001, 0x8002, 0x8013, 0x8014]),
    ] {
        gpu.vram[..4].copy_from_slice(&[0x8001, 0x8002, 0x0003, 0x0004]);
        gpu.write_now(0xe6ff_fffc | mask).unwrap();
        assert_eq!((gpu.status() >> 11) & 3, mask);
        image(&mut gpu, 0xa000_0000, 0, xy(4, 1));
        gpu.write_now(0x0012_0011).unwrap();
        gpu.write_now(0x0014_8013).unwrap();
        assert_eq!(&gpu.vram[..4], &expected);
    }
    assert_eq!(fill(&mut gpu, 0xff_ff_ff, 0, xy(1, 1)), 16);
    assert_eq!(&gpu.vram[..16], &[0x7fff; 16]);
}

#[test]
fn resets_discard_buffered_upload_pixels_but_a_readback_runs_on() {
    let mut gpu = Gpu::new().unwrap();
    let initial = gpu.status();
    for reset in [0x0100_0000, 0] {
        gpu.write_gp1(0x0400_0003).unwrap();
        gpu.write_now(0xe600_0001).unwrap();
        let after = if reset == 0 { initial } else { gpu.status() };
        image(&mut gpu, 0xa000_0000, 0, xy(4, 1));
        for pair in [0x0002_0001, 0x0004_0003] {
            gpu.write_now(pair).unwrap();
        }
        // 07SRS: GP1(00h) cut a 16x1 upload after four words and its row
        // stayed zero. Pixels reach VRAM 16 at a time or at the row's end.
        image(&mut gpu, 0xa000_0000, xy(0, 1), xy(4, 1));
        gpu.write_now(0x0006_0005).unwrap();
        gpu.write_gp1(reset).unwrap();
        assert_eq!(gpu.status(), after);
        assert_eq!(gpu.write_now(UNSUPPORTED_GP0), Err(BusFault::Unsupported));
        assert_eq!(&gpu.vram[..4], &[0x8001, 0x8002, 0x8003, 0x8004]);
        assert_eq!(&gpu.vram[VRAM_WIDTH..VRAM_WIDTH + 4], &[0; 4]);
        // 07SRS and 15GRS: GPUSTAT bit 27 stayed set and GPUREAD went on
        // returning the rectangle after either reset.
        image(&mut gpu, 0xc000_0000, 0, xy(4, 1));
        assert_eq!(gpu.read_gp0(), Ok(0x8002_8001));
        gpu.write_gp1(reset).unwrap();
        let ports = COMMAND_READY | READ_READY | WRITE_READY;
        assert_eq!(gpu.status() & ports, READ_READY | WRITE_READY);
        assert_eq!(gpu.write_now(0), Err(BusFault::Unsupported));
        assert_eq!(gpu.read_gp0(), Ok(0x8004_8003));
        assert_eq!(gpu.status(), after);
        // GPUREAD then keeps the last word, even after GP1(00h). Its value
        // after a GP1(00h) with no readback running is not modeled.
        assert_eq!(gpu.read_gp0(), Ok(0x8004_8003));
        gpu.write_gp1(reset).unwrap();
        let latch = if reset == 0 {
            Err(BusFault::Unsupported)
        } else {
            Ok(0x8004_8003)
        };
        assert_eq!(gpu.read_gp0(), latch);
        gpu.vram[..4].fill(0);
    }
    image(&mut gpu, 0xc000_0000, 0, xy(4, 1));
    gpu.reset(crate::devices::raster::Video::RESET);
    assert_eq!(gpu.status(), initial);
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    assert!(gpu.vram.iter().all(|&p| p == 0));
}

fn area(x: u32, y: u32) -> u32 {
    (y << 10) | x
}

fn no_work(gpu: &mut Gpu, words: &[u32]) {
    for &word in words {
        assert_eq!(gpu.write_now(word), Ok(0));
    }
}

fn pixel(gpu: &Gpu, x: usize, y: usize) -> u16 {
    gpu.vram[y * VRAM_WIDTH + x]
}

#[test]
fn flat_polygon_aliases_emit_each_completed_triangle_without_dithering() {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(31, 31), 0xe100_0600]);
    for opcode in [0x20, 0x21, 0x28, 0x29] {
        gpu.vram.fill(0);
        no_work(
            &mut gpu,
            &[
                (opcode << 24) | 0x80_80_80,
                xy(4, 4) | 0xc000_f800,
                xy(12, 4) | 0x3800_0000,
            ],
        );
        assert!(gpu.vram.iter().all(|&p| p == 0));
        let mut work = gpu.write_now(xy(4, 12)).unwrap();
        assert!(work > 0);
        assert_eq!(pixel(&gpu, 5, 5), 0x4210);
        assert_eq!(pixel(&gpu, 10, 10), 0);
        if opcode & 8 != 0 {
            assert_eq!(gpu.status() & COMMAND_READY, 0);
            work += gpu.write_now(xy(12, 12)).unwrap();
            assert_eq!(work, 64);
            for y in 4..12 {
                assert_eq!(
                    &gpu.vram[y * VRAM_WIDTH + 4..y * VRAM_WIDTH + 12],
                    &[0x4210; 8]
                );
            }
        }
        assert_eq!(gpu.status() & COMMAND_READY, COMMAND_READY);
        assert_eq!(
            gpu.vram.iter().filter(|&&p| p == 0x4210).count(),
            work as usize
        );
    }
    no_work(&mut gpu, &[0x2800_ff00, xy(4, 4), xy(4, 4), xy(12, 4)]);
    assert_eq!(gpu.status() & COMMAND_READY, 0);
    assert!(gpu.write_now(xy(4, 12)).unwrap() > 0);
    assert_eq!(pixel(&gpu, 5, 5), 0x03e0);
}

#[test]
fn gouraud_polygon_aliases_keep_rgb_payloads_with_command_like_high_bytes() {
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(31, 31)]);
    for opcode in [0x30, 0x31, 0x38, 0x39] {
        gpu.vram.fill(0);
        no_work(
            &mut gpu,
            &[
                (opcode << 24) | 0xf2,
                xy(4, 4),
                0xe600_f002,
                xy(20, 4),
                0xc0f0_0002,
            ],
        );
        assert!(gpu.vram.iter().all(|&p| p == 0));
        let first = gpu.write_now(xy(4, 20)).unwrap();
        assert!(first > 0);
        assert_eq!(pixel(&gpu, 5, 5), 0x043a);
        assert_eq!(pixel(&gpu, 17, 5), 0x0704);
        assert_eq!(pixel(&gpu, 5, 17), 0x6024);
        assert_eq!(pixel(&gpu, 9, 9), 0x252b);
        assert_eq!(pixel(&gpu, 18, 18), 0);
        if opcode & 8 != 0 {
            assert_eq!(gpu.status() & COMMAND_READY, 0);
            no_work(&mut gpu, &[0xe1f0_f0f2]);
            assert_eq!(gpu.status() & COMMAND_READY, 0);
            assert_eq!(pixel(&gpu, 18, 18), 0);
            assert_eq!(first + gpu.write_now(xy(20, 20)).unwrap(), 256);
            assert_eq!(pixel(&gpu, 18, 18), 0x6b56);
            assert_eq!(pixel(&gpu, 18, 9), 0x2745);
        }
        assert_eq!(gpu.status(), 0x1480_2000);
        assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    }
}

#[test]
fn gouraud_dither_follows_draw_mode_independently_of_draw_to_display() {
    let mut gpu = Gpu::new().unwrap();
    gpu.write_gp1(0x0300_0000).unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(15, 15)]);
    for (mode, expected) in [
        (0, 0x4210),
        (0x200, 0x3def),
        (0x400, 0x4210),
        (0x600, 0x3def),
    ] {
        no_work(
            &mut gpu,
            &[
                0xe100_0000 | mode,
                0x3080_8080,
                xy(4, 4),
                0x0080_8080,
                xy(12, 4),
                0x0080_8080,
            ],
        );
        assert!(gpu.write_now(xy(4, 12)).unwrap() > 0);
        assert_eq!(gpu.status() & 0x7ff, mode);
        assert_eq!(pixel(&gpu, 4, 4), expected);
        assert_eq!(pixel(&gpu, 5, 4), 0x4210);
    }
}

#[test]
fn polygon_work_uses_clipped_offset_area_before_each_destination_mask_test() {
    let mut gpu = Gpu::new().unwrap();
    no_work(
        &mut gpu,
        &[
            0xe3f0_0000 | area(6, 5),
            0xe4f0_0000 | area(9, 8),
            0xe5c0_0000 | (0x7fc << 11) | 8,
        ],
    );
    for mask in 0..4 {
        gpu.vram.fill(0x1234);
        for y in 5..=8 {
            let start = y * VRAM_WIDTH + 6;
            gpu.vram[start..start + 4].copy_from_slice(&[0x8001, 0x1234, 0x8001, 0x1234]);
        }
        no_work(
            &mut gpu,
            &[0xe600_0000 | mask, 0x2800_ff00, xy(0x7fc, 8), xy(4, 8)],
        );
        let first = gpu.write_now(xy(0x7fc, 16)).unwrap();
        assert_eq!(first + gpu.write_now(xy(4, 16)).unwrap(), 16);
        let green = 0x03e0 | ((mask as u16 & 1) << 15);
        let protected = if mask & 2 != 0 { 0x8001 } else { green };
        for y in 5..=8 {
            let start = y * VRAM_WIDTH + 6;
            assert_eq!(
                &gpu.vram[start..start + 4],
                &[protected, green, protected, green]
            );
        }
        assert_eq!(gpu.vram.iter().filter(|&&p| p != 0x1234).count(), 16);
    }
}

#[test]
fn both_gp1_resets_drop_pending_polygon_words_but_only_full_reset_clears_drawing_state() {
    let mut gpu = Gpu::new().unwrap();
    let initial = gpu.status();
    let parameters = [area(3, 3), area(12, 524), (1 << 11) | 1];
    let drawing = |gpu: &Gpu| {
        let regs = &gpu.regs.drawing;
        [regs.top_left, regs.bottom_right, regs.offset]
    };
    let quad = [
        0x3880_8080,
        xy(2, 2),
        0x0080_8080,
        xy(10, 2),
        0x0080_8080,
        xy(2, 10),
        0x0080_8080,
    ];
    for reset in [0, 0x0100_0000] {
        for prefix in 1..=quad.len() {
            gpu.reset(crate::devices::raster::Video::RESET);
            no_work(
                &mut gpu,
                &[
                    0xe1ff_ffff,
                    0xe3f0_0000 | parameters[0],
                    0xe4f0_0000 | parameters[1],
                    0xe5c0_0000 | parameters[2],
                ],
            );
            assert_eq!(gpu.status(), initial | 0x7ff);
            assert_eq!(drawing(&gpu), parameters);
            no_work(&mut gpu, &[0xe600_0001]);
            gpu.write_gp1(0x0400_0001).unwrap();
            let configured = gpu.status();
            for &word in &quad[..prefix] {
                gpu.write_now(word).unwrap();
            }
            gpu.write_gp1(reset).unwrap();
            assert_eq!(gpu.status(), if reset == 0 { initial } else { configured });
            assert_eq!(drawing(&gpu), if reset == 0 { [0; 3] } else { parameters });
            assert_eq!(gpu.write_now(UNSUPPORTED_GP0), Err(BusFault::Unsupported));
            assert_eq!(gpu.write_gp1(UNSUPPORTED_GP1), Err(BusFault::Unsupported));
            assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
            assert_eq!(pixel(&gpu, 4, 4), if prefix >= 6 { 0xbdef } else { 0 });
            assert_eq!(pixel(&gpu, 10, 10), 0);
        }
    }
}

#[test]
fn a_polygon_split_across_list_nodes_continues_in_direction_two_and_finishes_on_cpu() {
    use crate::devices::dma::{Dma, Port, Register};

    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe400_0000 | area(15, 15)]);
    gpu.write_gp1(0x0400_0002).unwrap();
    let words = [
        0x0300_0010,
        0x3880_8080,
        xy(4, 4),
        0xe680_8080,
        0x04ff_ffff,
        xy(12, 4),
        0xc080_8080,
        xy(4, 12),
        0xe180_8080,
    ];
    let mut ram = [0; 36];
    for (bytes, word) in ram.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        *bytes = word.to_le_bytes();
    }
    let mut dma = Dma::new();
    let mut spu = audio_spu::Spu::new().unwrap();
    let mut mdec = crate::devices::mdec::Mdec::new();
    let mut cd = crate::devices::cdrom::Cdrom::new(crate::devices::cdrom::Tray::Open);
    dma.write(Register::Priority, 8 << 8, u32::MAX);
    dma.write(Register::Control(Port::Gpu), 0x0100_0401, u32::MAX);
    for ticks in [9, 1, 1, 1] {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(ticks))
        );
    }
    // The GPU has taken the first node's words. The polygon is incomplete,
    // but the FIFO is empty, so direction 2 asks for the next node.
    assert_eq!(gpu.status() & 0x1e00_0000, WRITE_READY | DMA_REQUEST);
    assert_eq!(gpu.read_gp0(), Err(BusFault::Unsupported));
    assert_eq!(
        dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
        Ok(None)
    ); // the CPU's turn
    for ticks in [9, 1, 1, 1] {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(ticks))
        );
    }
    // The third vertex completed the first triangle, which is drawing.
    // Each Gouraud half costs 110 ticks of setup plus, on each row, 2.5
    // and 1 per pixel, at least 4.5.
    let first = gpu.busy_ticks();
    assert_eq!(first, 167);
    let drawn = gpu.take_drawn();
    assert_eq!(
        gpu.vram.iter().filter(|&&p| p == 0x4210).count(),
        drawn as usize
    );
    // The fourth color waits behind it, so direction 2 asks for nothing.
    assert_eq!(
        dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
        Ok(Some(1))
    );
    assert_eq!(gpu.status() & 0x1e00_0000, 0);
    assert!(!dma.armed());
    assert_eq!(dma.read(Register::Address(Port::Gpu)), 0x00ff_ffff);
    gpu.write_gp0(xy(12, 12)).unwrap();
    assert_eq!(gpu.busy_ticks(), first);
    assert_eq!(gpu.finish(), first + 158);
    assert_eq!(drawn + gpu.take_drawn(), 64);
    assert_eq!(
        gpu.status() & 0x1e00_0000,
        COMMAND_READY | WRITE_READY | DMA_REQUEST
    );
}

#[test]
fn raw_polygon_packets_sample_the_direct_image_and_charge_only_on_completed_uvs() {
    let mut gpu = Gpu::new().unwrap();
    image(&mut gpu, 0xa000_0000, xy(320, 256), xy(4, 4));
    for low in (1..16u32).step_by(2) {
        gpu.write_now(low | ((low + 1) << 16)).unwrap();
    }
    for (opcode, page) in [(0x25, 0x115), (0x2d, 0x195), (0x35, 0x195), (0x3d, 0x115)] {
        let quad = opcode & 8 != 0;
        let shaded = opcode & 16 != 0;
        assert_eq!(fill(&mut gpu, 0, xy(0, 4), xy(16, 4)), 64);
        no_work(
            &mut gpu,
            &[
                0xe400_0000 | area(15, 15),
                0xe1ff_fe00,
                (opcode << 24) | 0x12_34_56,
                xy(4, 4),
                0xe6ff_0000,
            ],
        );
        if shaded {
            no_work(&mut gpu, &[0x01ff_ffff]);
        }
        no_work(&mut gpu, &[xy(8, 4), ((0xf800 | page) << 16) | 4]);
        assert_eq!(gpu.status() & 0x7ff, 0x600 | page);
        if shaded {
            no_work(&mut gpu, &[0xc0a5_4321]);
        }
        no_work(&mut gpu, &[xy(4, 8)]);
        assert_eq!(pixel(&gpu, 4, 4), 0);
        assert_eq!(gpu.write_now(0xe200_0400), Ok(10));
        if quad {
            assert_eq!(gpu.status() & (COMMAND_READY | WRITE_READY), WRITE_READY);
            if shaded {
                no_work(&mut gpu, &[0xe600_0003]);
            }
            no_work(&mut gpu, &[xy(8, 8)]);
            assert_eq!(pixel(&gpu, 7, 7), 0);
            assert_eq!(gpu.write_now(0x00ff_0404), Ok(6));
        }
        assert_eq!(gpu.status(), 0x1480_2600 | page);
        for y in 0..4 {
            for x in 0..4 {
                let expected = if quad || x + y < 4 { 1 + x + y * 4 } else { 0 };
                assert_eq!(pixel(&gpu, 4 + x, 4 + y), expected as u16);
            }
        }
    }
}

const DIRECT_PAGE: u32 = 0x101;

fn draw_texel(gpu: &mut Gpu, page: u32, uv: u32) -> u16 {
    gpu.vram[0] = 0x5555;
    no_work(
        gpu,
        &[0x2500_0000, 0, uv, xy(1, 0), (page << 16) | uv, xy(0, 1)],
    );
    assert_eq!(gpu.write_now(uv), Ok(1));
    pixel(gpu, 0, 0)
}

fn stale_page() -> Gpu {
    let mut gpu = Gpu::new().unwrap();
    assert_eq!(fill(&mut gpu, 0x00_00_ff, xy(64, 0), xy(1, 1)), 16);
    assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), 0x001f);
    assert_eq!(fill(&mut gpu, 0x00_ff_00, xy(64, 0), xy(1, 1)), 16);
    gpu
}

#[test]
fn resetting_at_each_textured_quad_word_keeps_only_completed_triangles() {
    let mut gpu = Gpu::new().unwrap();
    let quad = [
        0x3d12_3456,
        xy(4, 4),
        0xffff_0000,
        0xe200_0000,
        xy(8, 4),
        (0xfc00 | DIRECT_PAGE) << 16,
        0x0100_0000,
        xy(4, 8),
        0xaaaa_0000,
        0xa000_0000,
        xy(8, 8),
        0xbbbb_0000,
    ];
    for reset in [0, 0x0100_0000] {
        for prefix in 1..quad.len() {
            gpu.reset(crate::devices::raster::Video::RESET);
            gpu.vram[64] = 0x2468;
            gpu.vram[72] = 0x1357;
            no_work(
                &mut gpu,
                &[0xe400_0000 | area(15, 15), 0xe100_0207, 0xe2f0_0401],
            );
            gpu.write_gp1(0x0400_0002).unwrap();
            for (i, &word) in quad[..prefix].iter().enumerate() {
                assert_eq!(gpu.write_now(word), Ok(if i == 8 { 10 } else { 0 }));
            }
            let mode = if prefix >= 6 {
                0x200 | DIRECT_PAGE
            } else {
                0x207
            };
            assert_eq!(gpu.status() & 0x7ff, mode);
            // The GPU has taken every word, so the FIFO is empty and both
            // FIFO directions ask for more, though the packet is incomplete.
            for direction in [2, 1] {
                gpu.write_gp1(0x0400_0000 | direction).unwrap();
                assert_eq!(gpu.status() & 0x1e00_0000, WRITE_READY | DMA_REQUEST);
            }
            gpu.write_gp1(reset).unwrap();
            assert_eq!(gpu.status() & 0x7ff, if reset == 0 { 0 } else { mode });
            assert_eq!(gpu.regs.texture_window, if reset == 0 { 0 } else { 0x401 });
            assert_eq!(gpu.status() & COMMAND_READY, COMMAND_READY);
            assert_eq!(pixel(&gpu, 4, 4), if prefix >= 9 { 0x1357 } else { 0 });
            assert_eq!(pixel(&gpu, 7, 7), 0);
            let expected = if reset == 0 { 0x2468 } else { 0x1357 };
            assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), expected);
        }
    }
}

fn upload_row(gpu: &mut Gpu, x: u32, y: u32, pixels: &[u16]) {
    assert!(!pixels.is_empty());
    image(gpu, 0xa000_0000, xy(x, y), xy(pixels.len() as u32, 1));
    for pair in pixels.chunks(2) {
        let hi = pair.get(1).copied().unwrap_or(0);
        assert_eq!(
            gpu.write_now(u32::from(pair[0]) | (u32::from(hi) << 16)),
            Ok(0)
        );
    }
}

fn upload_indexed_fixture(gpu: &mut Gpu) {
    upload_row(gpu, 960, 256, &[0xf210, 0x012f]);
    upload_row(gpu, 960, 257, &[0x100f, 0xff80, 0x0100, 0x0f02]);
    let mut palette = [0x2badu16; 256];
    for (i, color) in [
        (0, 0x001f),
        (1, 0),
        (2, 0x8000),
        (15, 0xfc00),
        (16, 0x03e0),
        (128, 0x1234),
        (255, 0x7fff),
    ] {
        palette[i] = color;
    }
    upload_row(gpu, 1008, 300, &palette);
}

#[test]
fn indexed_fixture_preserves_packed_words_and_wraps_the_palette_on_one_row() {
    let mut gpu = Gpu::new().unwrap();
    gpu.vram.fill(0x55aa);
    upload_indexed_fixture(&mut gpu);
    for (x, y, pair) in [
        (960, 256, 0x012f_f210),
        (960, 257, 0xff80_100f),
        (962, 257, 0x0f02_0100),
        (1006, 300, 0x55aa_55aa),
        (1008, 300, 0x0000_001f),
        (1010, 300, 0x2bad_8000),
        (1022, 300, 0xfc00_2bad),
        (0, 300, 0x2bad_03e0),
        (112, 300, 0x2bad_1234),
        (238, 300, 0x7fff_2bad),
        (240, 300, 0x55aa_55aa),
        (0, 301, 0x55aa_55aa),
    ] {
        image(&mut gpu, 0xc000_0000, xy(x, y), xy(2, 1));
        assert_eq!(gpu.read_gp0(), Ok(pair), "VRAM ({x},{y})");
    }
}

#[path = "indexed_tests.rs"]
mod indexed_tests;

fn submit(gpu: &mut Gpu, words: &[u32]) -> u32 {
    words
        .iter()
        .map(|&w| {
            gpu.write_now(w)
                .unwrap_or_else(|e| panic!("GP0({:02x}), word {w:08x}: {e:?}", words[0] >> 24))
        })
        .sum()
}

fn read(gpu: &mut Gpu, x: u32, y: u32, w: u32, h: u32) -> Vec<u16> {
    image(gpu, 0xc000_0000, xy(x, y), xy(w, h));
    let mut pixels = Vec::with_capacity((w * h) as usize);
    let mut word = 0;
    for _ in 0..(w * h).div_ceil(2) {
        word = gpu.read_gp0().unwrap();
        pixels.extend([word as u16, (word >> 16) as u16]);
    }
    pixels.truncate((w * h) as usize);
    // The transfer is over, and GPUREAD keeps returning its last word.
    assert_eq!(gpu.status() & READ_READY, 0);
    assert_eq!(gpu.read_gp0(), Ok(word));
    pixels
}

// The capture hashes the little-endian 16-bit VRAM pixels, including bit 15.
fn crc32(pixels: &[u16]) -> u32 {
    let mut crc = u32::MAX;
    for byte in pixels.iter().flat_map(|p| p.to_le_bytes()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[path = "rectangle_tests.rs"]
mod rectangle_tests;

#[path = "line_tests.rs"]
mod line_tests;

#[path = "copy_tests.rs"]
mod copy_tests;

#[path = "state_tests.rs"]
mod state_tests;

#[path = "fifo_tests.rs"]
mod fifo_tests;

#[path = "composition_tests.rs"]
mod composition_tests;

#[path = "cost_tests.rs"]
mod cost_tests;

#[test]
fn texture_cache_tracks_page_base_and_four_bit_class_not_abr_or_other_depth_changes() {
    for (mode, expected) in [
        (DIRECT_PAGE, 0x001f),
        (0x761, 0x001f),
        (0x181, 0x001f),
        (0x081, 0x001f),
        (0x001, 0x03e0),
        (0x102, 0x03e0),
        (0x111, 0x03e0),
    ] {
        let mut gpu = stale_page();
        no_work(&mut gpu, &[0xe100_0000 | mode, 0xe100_0000 | DIRECT_PAGE]);
        assert_eq!(
            draw_texel(&mut gpu, DIRECT_PAGE, 0),
            expected,
            "E1 {mode:03x}"
        );
    }
    for (page, expected) in [
        (0x161, 0x001f),
        (0x181, 0x001f),
        (0x102, 0x03e0),
        (0x111, 0x03e0),
    ] {
        let mut gpu = stale_page();
        no_work(
            &mut gpu,
            &[0x2500_0000, xy(4, 4), 0, xy(5, 4), page << 16, xy(4, 5), 0],
        );
        assert_eq!(gpu.status(), 0x1480_2000 | page);
        assert_eq!(
            draw_texel(&mut gpu, DIRECT_PAGE, 0),
            expected,
            "off-area tpage {page:03x}"
        );
    }
}

#[test]
fn changing_page_at_uv1_invalidates_an_overlapping_texel_before_drawing() {
    let packet = [0x2500_0000, xy(4, 4), 0, xy(5, 4), 0x0100_0040];
    for (prefix, page, uv, expected) in [(4, DIRECT_PAGE, 0, 0x001f), (5, 0x100, 64, 0x03e0)] {
        let mut gpu = stale_page();
        no_work(&mut gpu, &packet[..prefix]);
        assert_eq!(gpu.status() & 0x7ff, page);
        gpu.write_gp1(0x0100_0000).unwrap();
        assert_eq!(draw_texel(&mut gpu, page, uv), expected);
    }
}

#[test]
fn both_image_directions_invalidate_at_size_not_header_origin_or_first_data_word() {
    for opcode in [0xa0, 0xbf, 0xc0, 0xdf] {
        let header = [opcode << 24, xy(900, 300), xy(1, 1)];
        for prefix in 1..=header.len() {
            let mut gpu = stale_page();
            no_work(&mut gpu, &header[..prefix]);
            // A reset cuts a partial header or upload; a started readback
            // runs on through it, so read its word.
            if gpu.read_ready() {
                gpu.read_gp0().unwrap();
            }
            gpu.write_gp1(0x0100_0000).unwrap();
            let expected = if prefix == 3 { 0x03e0 } else { 0x001f };
            assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), expected);
        }
    }
}

#[test]
fn cache_survives_primitives_window_and_fifo_reset_until_explicit_clear() {
    let mut gpu = stale_page();
    assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), 0x001f);
    no_work(
        &mut gpu,
        &[0xe400_0000 | area(65, 1), 0x20ff_0000, xy(64, 0), xy(65, 0)],
    );
    assert_eq!(gpu.write_now(xy(64, 1)), Ok(1));
    assert_eq!(pixel(&gpu, 64, 0), 0x7c00);
    no_work(&mut gpu, &[0xe2f0_0001, 0x2500_0000, 0]);
    gpu.write_gp1(0x0100_0000).unwrap();
    assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), 0x001f);
    no_work(&mut gpu, &[0x01ff_ffff]);
    assert_eq!(draw_texel(&mut gpu, DIRECT_PAGE, 0), 0x7c00);
}

#[test]
fn full_resets_clear_resident_texels_before_another_page_selection() {
    let mut gpu = stale_page();
    let vertices = [0, xy(1, 0), xy(0, 1)].map(|pos| Vertex::new(pos, 0).with_uv(0));
    for (machine_reset, expected) in [(false, 0x03e0), (true, 0x5555)] {
        if machine_reset {
            gpu.reset(crate::devices::raster::Video::RESET);
        } else {
            gpu.write_gp1(0).unwrap();
        }
        gpu.vram[0] = 0x5555;
        gpu.render.batch.begin(raster::DRAW, DIRECT_PAGE, 0);
        gpu.render.batch.window = 0;
        gpu.render.batch.clut = 0;
        let work = gpu.regs.drawing.draw(
            &mut gpu.render,
            &mut gpu.vram,
            vertices,
            Style::new(PolygonOp(0x25), DIRECT_PAGE, 0),
            &mut cost::Meter::default(),
        );
        assert_eq!(work, 1);
        assert_eq!(pixel(&gpu, 0, 0), expected);
    }
}

#[test]
fn raw_texels_skip_only_zero_preserve_stp_and_apply_each_destination_mask() {
    let mut gpu = Gpu::new().unwrap();
    image(&mut gpu, 0xa000_0000, xy(64, 0), xy(4, 1));
    no_work(
        &mut gpu,
        &[0x8000_0000, 0x8abc_1234, 0xe400_0000 | area(15, 15)],
    );
    let row = 4 * VRAM_WIDTH + 4;
    for mask in 0..4 {
        gpu.vram[row..row + 4].copy_from_slice(&[0x0567, 0x1111, 0x2222, 0x8333]);
        no_work(
            &mut gpu,
            &[
                0xe600_0000 | mask,
                0x2500_0000,
                xy(4, 4),
                0,
                xy(8, 4),
                (DIRECT_PAGE << 16) | 4,
                xy(4, 5),
            ],
        );
        assert_eq!(gpu.write_now(0), Ok(4));
        let set = (mask as u16 & 1) << 15;
        let last = if mask & 2 != 0 { 0x8333 } else { 0x8abc };
        assert_eq!(
            &gpu.vram[row..row + 4],
            &[0x0567, 0x8000, 0x1234 | set, last]
        );
    }
}

/// Rows 0-3 of column `x`, as drawn (true) or left zero.
fn rows(gpu: &Gpu, x: usize) -> [bool; 4] {
    core::array::from_fn(|y| gpu.vram[y * VRAM_WIDTH + x] != 0)
}

/// A fill at x 0, a rectangle at x 32, a flat triangle over x 64-79 and a
/// vertical line at x 96, each over rows 0-3, then clears them.
fn draw_four(gpu: &mut Gpu) -> [[bool; 4]; 4] {
    for word in [
        0xe300_0000,
        0xe400_0000 | (511 << 10) | 1023,
        0x0200_00ff,
        0,
        xy(16, 4),
        0x6000_ff00,
        xy(32, 0),
        xy(4, 4),
        0x2000_00ff,
        xy(64, 0),
        xy(80, 0),
        xy(64, 8),
        0x4000_ffff,
        xy(96, 0),
        xy(96, 3),
    ] {
        gpu.write_now(word).unwrap();
    }
    gpu.finish();
    let seen = [0, 32, 64, 96].map(|x| rows(gpu, x));
    gpu.vram.fill(0);
    seen
}

#[test]
fn a_480_line_field_skips_the_rows_on_display_unless_e1_allows_them() {
    let mut gpu = Gpu::new().unwrap();
    let odd = [false, true, false, true];
    let even = [true, false, true, false];
    assert_eq!(draw_four(&mut gpu), [[true; 4]; 4]);
    // The long field shows even rows; drawing fills the odd ones.
    gpu.set_field(Some(false));
    assert_eq!(draw_four(&mut gpu), [odd; 4]);
    gpu.set_field(Some(true));
    assert_eq!(draw_four(&mut gpu), [even; 4]);
    // An odd display start shows the other rows.
    gpu.write_gp1(0x0500_0000 | (1 << 10)).unwrap();
    assert_eq!(draw_four(&mut gpu), [odd; 4]);
    // E1 bit 10 allows drawing to the displayed rows.
    gpu.write_now(0xe100_0400).unwrap();
    assert_eq!(draw_four(&mut gpu), [[true; 4]; 4]);
    gpu.write_now(0xe100_0000).unwrap();
    assert_eq!(draw_four(&mut gpu), [odd; 4]);
    // Uploads and copies are not drawing.
    image(&mut gpu, 0xa000_0000, 0, xy(2, 4));
    for _ in 0..4 {
        gpu.write_now(0x1234_5678).unwrap();
    }
    for word in [0x8000_0000, 0, xy(8, 0), xy(2, 4)] {
        gpu.write_now(word).unwrap();
    }
    gpu.finish();
    assert_eq!([rows(&gpu, 0), rows(&gpu, 8)], [[true; 4]; 2]);
    // Without a 480-line field nothing is skipped.
    gpu.vram.fill(0);
    gpu.set_field(None);
    assert_eq!(draw_four(&mut gpu), [[true; 4]; 4]);
}

#[test]
fn gp1_09h_survives_gpu_reset_and_a_second_megabyte_page_is_refused() {
    let mut gpu = Gpu::new().unwrap();
    // Without GP1(09h), E1 bit 11 has no effect on a 1 MiB console.
    assert_eq!(gpu.write_now(0xe100_0800), Ok(0));
    assert_eq!(gpu.write_gp1(0x0900_0001), Ok(()));
    gpu.write_gp1(0).unwrap();
    assert_eq!(gpu.write_now(0xe100_0800), Err(BusFault::Unsupported));
    assert_eq!(gpu.write_now(0xe100_0000), Ok(0));
    assert_eq!(gpu.write_gp1(0x09ff_fffe), Ok(()));
    assert_eq!(gpu.write_now(0xe100_0800), Ok(0));
}

#[cfg(feature = "resident-vram")]
#[test]
fn native_vram_survives_a_frontend_boundary_and_partial_cpu_upload() {
    use raster::{VramTiles, VramVisibility};

    struct NativeFill(VramVisibility, Vec<u16>);
    impl Rasterizer for NativeFill {
        #[cfg(feature = "geometry-timing")]
        fn supports_texture_timing(&self) -> bool {
            true
        }

        fn uses_batch_cache(&self) -> bool {
            cfg!(feature = "geometry-timing")
        }

        fn vram_visibility(&self) -> VramVisibility {
            self.0
        }

        fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
            batch.drain_uploads(|upload| self.1[upload.clone()].copy_from_slice(&vram[upload]));
            #[cfg(feature = "geometry-timing")]
            if batch.kind != raster::FILL {
                let mut draw = Batch::new();
                draw.begin(raster::DRAW, 0, 0);
                for &span in &batch.rows[..batch.count as usize] {
                    match (span.address, span.length) {
                        (0, 1) => {
                            // The overlapping CPU edit reaches the GPU while
                            // the CPU mirror of the original fill is stale.
                            assert!(self.0 == VramVisibility::OnContextDestroy);
                            assert_eq!(vram[0], 0);
                            assert_eq!(span.base, [0, 31 << 15, 0, 0, 0]);
                        }
                        (0 | 64 | 1024, 16) => assert_eq!(span.base, [31 << 15, 0, 0, 0, 0]),
                        (32, 16) => assert_eq!(span.base, [0, 0, 31 << 15, 0, 0]),
                        other => panic!("unexpected fill or edit {other:?}"),
                    }
                    draw.push(span);
                }
                return raster::Reference::default().execute(&mut self.1, &mut draw);
            }
            assert_eq!(batch.kind, raster::FILL);
            for span in &batch.rows[..batch.count as usize] {
                let first = span.address as usize;
                self.1[first..first + span.length as usize].fill(batch.color as u16);
            }
            true
        }

        fn read_tiles(&mut self, vram: &mut [u16], tiles: &VramTiles, edits: &Batch) -> bool {
            tiles.copy_pixels(&self.1, vram, edits, None);
            true
        }
    }

    for policy in [
        VramVisibility::OnCpuRead,
        VramVisibility::BeforeFrontend,
        VramVisibility::OnContextDestroy,
    ] {
        let mut gpu = Gpu::new().unwrap();
        gpu.set_renderer(Box::new(NativeFill(policy, vec![0; 1024 * 512])));
        #[cfg(feature = "geometry-timing")]
        {
            assert!(gpu.render.preview.is_some());
            assert!(gpu.render.queued.is_none());
            assert!(gpu.render.pending.is_none());
        }
        fill(&mut gpu, 0xff, 0, xy(16, 1));
        assert_eq!(gpu.vram[1], 0);
        gpu.frontend_boundary().unwrap();
        #[cfg(feature = "geometry-timing")]
        assert_eq!(
            gpu.render.in_flight.is_some(),
            policy == VramVisibility::OnContextDestroy
        );
        let checkpoint = if policy == VramVisibility::BeforeFrontend {
            31
        } else {
            0
        };
        assert_eq!(gpu.vram[1], checkpoint);

        // A disjoint CPU edit must leave the first tile on the GPU. A
        // second, overlapping edit has to preserve its fifteen neighbors.
        image(&mut gpu, 0xa000_0000, xy(48, 0), xy(1, 1));
        gpu.write_now(0x1234).unwrap();
        #[cfg(feature = "geometry-timing")]
        assert_eq!(gpu.vram[1], checkpoint);
        image(&mut gpu, 0xa000_0000, 0, xy(1, 1));
        gpu.write_now(0x03e0).unwrap();
        #[cfg(feature = "geometry-timing")]
        if policy == VramVisibility::OnContextDestroy {
            assert!(gpu.render.in_flight.is_some());
            assert!(gpu.render.preview.as_ref().unwrap().has_work());
            assert_eq!(gpu.vram[1], 0);
        }
        fill(&mut gpu, 0xff0000, xy(32, 0), xy(16, 1));
        image(&mut gpu, 0xc000_0000, 0, xy(2, 1));
        assert_eq!(gpu.read_gp0(), Ok(0x001f_03e0));
        fill(&mut gpu, 0xff, xy(64, 0), xy(16, 1));
        gpu.checkpoint_vram().unwrap();
        assert_eq!(gpu.vram[64], 31);
        assert_eq!(gpu.vram[48], 0x1234);

        #[cfg(feature = "geometry-timing")]
        {
            // Checkpoint halfway through a row. The CPU owns only the
            // first block and the GPU still owns the neighboring scanline.
            fill(&mut gpu, 0xff, 0, xy(16, 2));
            image(&mut gpu, 0xa000_0000, 0, xy(32, 1));
            for _ in 0..8 {
                gpu.write_now(0x1234_1234).unwrap();
            }
            assert!(gpu.render.in_flight.is_some());
            assert!(gpu.render.batch.has_upload());
            gpu.checkpoint_vram().unwrap();
            assert_eq!(&gpu.vram[..16], &[0x1234; 16]);
            assert_eq!(&gpu.vram[1024..1040], &[31; 16]);
        }
    }
}
