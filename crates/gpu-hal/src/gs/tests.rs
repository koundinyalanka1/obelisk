use super::*;
use device::devices;
pub(super) use soft::SoftGpu;

mod coverage;
mod device;
mod packet;
mod soft;

#[test]
fn every_format_packs_a_page_without_overlaps() {
    for format in [0, 1, 2, 10, 19, 20, 27, 36, 44, 48, 49, 50, 58] {
        let surface = Surface {
            format,
            base: 0,
            width: 2,
        };
        let (w, h) = match format {
            19 => (128, 64),
            20 => (128, 128),
            2 | 10 | 50 | 58 => (64, 64),
            _ => (64, 32),
        };
        let mut used = [0u32; 2048];
        for y in 0..h {
            for x in 0..w {
                let (word, shift, mask) = surface.address(x, y);
                assert_eq!(used[word] & (mask << shift), 0, "PSM {format} at {x},{y}");
                used[word] |= mask << shift;
            }
        }
        assert!(
            used.iter()
                .all(|v| v.count_ones() as usize == w * h * surface.bits() / 2048)
        );
        assert_eq!(surface.address(w, 0).0, surface.address(0, 0).0 + 2048);
    }
}

#[test]
fn frame_addresses_match_independent_swizzles_across_depth_layouts() {
    for (color, z, width) in [(0, 0, 0), (0, 511, 7), (511, 3, 63)] {
        for format in [0, 1, 2, 10, 0x30, 0x31, 0x32, 0x3a] {
            let fb = Surface::frame(color | width << 16 | format << 24);
            for depth_format in [0x30, 0x31, 0x32, 0x3a] {
                let zb = Surface {
                    base: z * 32,
                    width: fb.width,
                    format: depth_format,
                };
                for y in [0, 7, 31, 32, 63, 64, 2047] {
                    for x in (0..128).chain([2047]) {
                        assert_eq!(
                            fb.frame_address(x, y, zb, zb.address(x, y)),
                            fb.scalar_address(x, y),
                            "color {format:x}, depth {depth_format:x} at {x},{y}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn solid_sprites_match_pixel_pipeline_across_clip_and_wrap() {
    let mut fast = Reference::new().unwrap();
    let mut reference = Reference::new().unwrap();
    for gs in [&mut fast, &mut reference] {
        gs.raster.as_mut().unwrap().vram.as_mut_slice().fill(0x7d);
        gs.raster.as_mut().unwrap().dirty.0.fill(0);
    }
    for (ctx, format, mask, test, scan) in [
        (0, 0, 0, 0, 0),
        (1, 1, 0, 0x30000, 0),
        (1, 0, 0xff0000, 0, 0),
        (0, 0, 0, 0, 2),
        (0, 1, 0, 0, 3),
    ] {
        for (gs, alpha) in [(&mut fast, 0), (&mut reference, 3)] {
            // ATE with ATST=ALWAYS forces the per-pixel path.
            gs.reg(0, 6 | (ctx as u64) << 9);
            gs.reg(0x40 + ctx, 0x00410003_00870005);
            gs.reg(0x4c + ctx, 511 | 3 << 16 | format << 24 | mask << 32);
            gs.reg(0x4a + ctx, ctx as u64);
            gs.reg(0x47 + ctx, test | alpha);
            gs.reg(0x22, scan);
            gs.reg(1, 0);
            gs.reg(5, (70 << 20) | (142 << 4));
            gs.reg(1, 0x167ca051 + format + scan);
            gs.reg(5, 1);
        }
        assert!(
            fast.raster.as_ref().unwrap().vram.as_slice()
                == reference.raster.as_ref().unwrap().vram.as_slice()
        );
        assert_eq!(
            fast.raster.as_ref().unwrap().dirty.0,
            reference.raster.as_ref().unwrap().dirty.0
        );
    }
}

#[test]
fn transfers_and_indexed_aliases_share_local_storage() {
    let mut gs = Reference::new().unwrap();
    let fb = Surface::frame(1 << 16);
    gs.write(fb, 0, 0, 0xab000000);
    gs.reg(0x50, 0x01010000_01010000);
    gs.reg(0x52, 1 << 32 | 4);
    gs.reg(0x53, 0);
    gs.upload(0x0807060504030201);
    gs.upload(0x0c0b0a09);
    assert_eq!(gs.read(fb, 0, 0), 0xab030201);
    assert_eq!(gs.read(fb, 2, 0), 0x090807);
    gs.reg(0x53, 1);
    assert_eq!(gs.download(), 0x0807060504030201);
    assert_eq!(gs.download(), 0x0c0b0a09);
    for (format, expected) in [(27, 0xab), (36, 11), (44, 10)] {
        assert_eq!(gs.read(Surface { format, ..fb }, 0, 0), expected)
    }
    gs.reg(0x50, 0x00010020_00010000);
    gs.reg(0x53, 2);
    assert_eq!(gs.read(Surface { base: 32, ..fb }, 0, 0), 0xab030201);
}

#[test]
fn indexed_pixels_interleave_columns_like_the_hardware() {
    // Games upload 4-bit and 8-bit textures pre-swizzled as 32-bit words.
    // The first word of a column holds alternate 8-pixel groups of rows 0 and 2.
    let mut gs = Reference::new().unwrap();
    let ct32 = Surface {
        base: 0,
        width: 2,
        format: 0,
    };
    gs.write(ct32, 0, 0, 0x7654_3210);
    let t4 = Surface { format: 20, ..ct32 };
    for (nibble, (x, y)) in [
        (0, 0),
        (4, 2),
        (8, 0),
        (12, 2),
        (16, 0),
        (20, 2),
        (24, 0),
        (28, 2),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(gs.read(t4, x, y), nibble as u32);
    }
    gs.write(ct32, 0, 0, 0x3322_1100);
    let t8 = Surface { format: 19, ..ct32 };
    for (byte, (x, y)) in [(0, 0), (4, 2), (8, 0), (12, 2)].into_iter().enumerate() {
        assert_eq!(gs.read(t8, x, y), byte as u32 * 0x11);
    }
}

#[test]
fn constant_triangle_attributes_survive_exact_alpha_and_depth_tests() {
    let mut gs = Reference::new().unwrap();
    let fb = Surface::frame(10 << 16);
    let z = Surface {
        base: 32,
        width: 10,
        format: 48,
    };
    // At (2, 1) the independently rounded weights 0.7, 0.2 and 0.1
    // sum to less than one. The whole triangle has alpha 128 and Z 256.
    gs.write(z, 2, 1, 256);
    gs.reg(0x4e, 1);
    gs.reg(0x47, 0x50809); // Z >= destination and alpha == 128
    gs.reg(0, 3 | 8);
    gs.reg(1, 0x80402010);
    for (x, y) in [(0, 0), (10, 0), (0, 10)] {
        gs.reg(5, (256 << 32) | (y << 20) | (x << 4));
    }
    for y in 0..10 {
        for x in 0..10 - y {
            assert_eq!(gs.read(fb, x, y), 0x80402010, "{x}, {y}");
            assert_eq!(gs.read(z, x, y), 256);
        }
    }
}

#[test]
fn destination_alpha_depth_blend_and_alpha_failure() {
    let mut gs = Reference::new().unwrap();
    let fb = Surface::frame(10 << 16);
    let z = Surface {
        base: 32,
        width: 10,
        format: 48,
    };
    gs.reg(0x4e, 1);
    gs.write(fb, 0, 0, 0x80000020);
    gs.write(z, 0, 0, 42);
    gs.reg(1, 0x40000060);
    gs.reg(0x47, 0x74000);
    gs.reg(5, 43 << 32);
    assert_eq!(gs.read(z, 0, 0), 42);
    gs.reg(0x47, 0x7c000);
    gs.reg(5, 42 << 32);
    assert_eq!(gs.read(fb, 0, 0), 0x80000020);
    gs.reg(0, 64);
    gs.reg(0x42, 0x44);
    gs.reg(5, 43 << 32);
    assert_eq!(gs.read(fb, 0, 0), 0x40000040);
    assert_eq!(gs.read(z, 0, 0), 43);
    gs.reg(0, 0);
    gs.reg(0x47, 0x32001);
    gs.reg(5, 44 << 32);
    assert_eq!(gs.read(fb, 0, 0), 0x40000040);
    assert_eq!(gs.read(z, 0, 0), 44);
}

#[test]
fn bilinear_and_display_circuits_use_distinct_strides() {
    let mut gs = Reference::new().unwrap();
    let tex = 32 | (1 << 14) | (1 << 26) | (1 << 35);
    let surface = Surface::texture(tex);
    gs.write(surface, 0, 0, 0xff);
    gs.write(surface, 1, 0, 0xff0000);
    gs.reg(6, tex);
    gs.reg(0, 0x110);
    gs.reg(0x14, 32 | 64); // Linear for either sign of LOD.
    gs.reg(3, 16 | (8 << 16));
    gs.reg(5, 0);
    let mut out = [0; 2];
    gs.display[0] = 1;
    gs.display[7] = 10 << 9;
    gs.display[8] = 1 << 32;
    gs.scanout(&mut out, false);
    assert_eq!(out, [0xff7f007f, 0xff000000]);
    gs.display[0] = 3 | 32;
    gs.display[9] = (1 << 9) | 1;
    gs.scanout(&mut out, false);
    assert_eq!(out, [0xffff0000, 0xff0000ff]);
    gs.display[0] |= 255 << 8;
    gs.scanout(&mut out, false);
    assert_eq!(out, [0xff7f007f, 0xff000000]);
}

#[test]
fn stage_coalesces_pages_and_rebuilds_after_context_loss() {
    let mut gs = Reference::new().unwrap();
    let mut s = Submission::default();
    // Bytes that the host sends, and where the device copies them.
    let mut stage = |gs: &mut Reference, full: bool| {
        let mut bytes = 0;
        s.stage(gs, full, |_, data| bytes += data.len());
        let copies: Vec<_> = s.work().0.iter().map(|&[_, to, size]| [to, size]).collect();
        s.commit();
        (bytes, copies)
    };
    for full in [false, true] {
        assert_eq!(stage(&mut gs, full), (4 << 20, vec![[0, 4 << 20]]));
    }
    for page in [2, 3, 9] {
        gs.write(Surface::frame(page), 0, 0, 1);
    }
    let copies = vec![[2 * 8192, 2 * 8192], [9 * 8192, 8192]];
    assert_eq!(stage(&mut gs, false), (3 * 8192, copies));
    assert_eq!(stage(&mut gs, false), (0, vec![]));
}

/// The device reads the region of a submission until it has finished, so the
/// host must write the next one elsewhere.
#[test]
fn each_submission_stays_in_its_region_until_it_is_committed() {
    let mut gs = Reference::new().unwrap();
    gs.attach_backend(Box::new(SoftGpu::new()));
    let mut s = Submission::default();
    let mut regions = Vec::new();
    for field in 0..2 * REGIONS as u64 + 1 {
        // A page from the CPU, a texture version, an upload pass and draws.
        gs.write(Surface::frame(100 + field), 0, 0, 1);
        gradient_scene(&mut gs, 0, 0, 19, true);
        gs.reg(0x50, (4 | 1 << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, 16 | 16 << 32);
        gs.reg(0x53, 0);
        for word in 0..128 {
            gs.upload(word);
        }
        gs.reg(0, 6);
        gs.reg(5, 0);
        gs.reg(5, 256 | 256 << 16);
        let mut spans: [Vec<_>; 2] = Default::default();
        for sent in &mut spans {
            let r = gs.raster.as_mut().unwrap();
            assert!(s.is_due(&r.dirty.0, &r.batch, false));
            let dirty = r.dirty.0;
            s.stage(&mut gs, false, |offset, bytes| {
                sent.push((offset, bytes.len()))
            });
            // As after a dropped frame, stage the same work once more.
            gs.raster.as_mut().unwrap().dirty.0 = dirty;
        }
        assert_eq!(spans[0], spans[1]);
        let start = spans[0].iter().map(|&(offset, _)| offset).min().unwrap();
        let end = spans[0].iter().map(|&(offset, size)| offset + size).max();
        let used = start..end.unwrap();
        let (copies, passes) = s.work();
        assert!(
            copies.iter().all(|&[from, to, size]| {
                used.contains(&(from as usize)) && to + size <= 4 << 20
            })
        );
        let uploads = passes.iter().filter(|pass| pass[3] & 32768 != 0);
        assert!(uploads.clone().count() != 0 && passes.len() > uploads.clone().count());
        assert!(
            passes
                .iter()
                .all(|pass| used.contains(&(4 * pass[0] as usize)))
        );
        assert!(
            uploads
                .clone()
                .all(|pass| used.contains(&(4 * pass[2] as usize)))
        );
        regions.push((s.region(), used));
        s.commit();
        let r = gs.raster.as_mut().unwrap();
        r.dirty.0.fill(0);
        assert!(!s.is_due(&r.dirty.0, &r.batch, false));
        assert!(s.is_due(&r.dirty.0, &r.batch, true));
        r.batch.clear();
        assert!(!s.is_due(&r.dirty.0, &r.batch, false));
    }
    for (i, (region, used)) in regions.iter().enumerate() {
        assert_eq!(*region, i % REGIONS);
        assert!(used.start >= 4 << 20 && used.end <= GS_BUFFER_SIZE);
        let next = &regions[i + 1..regions.len().min(i + REGIONS)];
        assert!(
            next.iter()
                .all(|(_, n)| n.end <= used.start || n.start >= used.end)
        );
    }
}

fn flat_scene(gs: &mut Reference) {
    gs.reg(0x40, 0x001f0002_00230001);
    gs.reg(0x4c, 10 << 16);
    gs.reg(0, 6);
    gs.reg(1, 0x80010203);
    gs.reg(5, 0);
    gs.reg(5, 0x02000200);
    gs.reg(0, 0x43);
    gs.reg(0x42, 0x44);
    gs.reg(0x47, 0xc000);
    gs.reg(1, 0x407f10ff);
    gs.reg(5, 0x00100010);
    gs.reg(5, 0x00300200);
    gs.reg(5, 0x01400020);
    gs.reg(0, 0);
    gs.reg(0x47, 0);
    gs.reg(0x4c, 0xff0000 << 32 | 10 << 16);
    gs.reg(1, 0x90325374);
    gs.reg(5, 0x00e00170);
}

#[test]
fn deferred_draws_checkpoint_before_local_reads_and_transfer_feedback() {
    let mut reference = Reference::new().unwrap();
    let mut deferred = Reference::new().unwrap();
    deferred.enable_compute();
    flat_scene(&mut reference);
    flat_scene(&mut deferred);
    assert!(
        deferred.raster.as_ref().unwrap().vram.as_slice()
            != reference.raster.as_ref().unwrap().vram.as_slice()
    );
    let before = deferred.raster.as_ref().unwrap().regs;
    deferred.checkpoint();
    assert_eq!(deferred.raster.as_ref().unwrap().regs, before);
    assert!(
        deferred.raster.as_ref().unwrap().vram.as_slice()
            == reference.raster.as_ref().unwrap().vram.as_slice()
    );
    for gs in [&mut reference, &mut deferred] {
        flat_scene(gs);
        gs.reg(0x50, 10 << 16);
        gs.reg(0x51, 2 << 16 | 1);
        gs.reg(0x52, 1 << 32 | 2);
        gs.reg(0x53, 1);
    }
    assert_eq!(deferred.download(), reference.download());
    assert!(
        deferred.raster.as_ref().unwrap().vram.as_slice()
            == reference.raster.as_ref().unwrap().vram.as_slice()
    );
}

#[test]
fn a_dropped_frame_retries_draws_and_a_new_device_gets_the_whole_stream() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    let mut submission = Submission::default();
    flat_scene(&mut gs);
    let stage = |s: &mut Submission, gs: &mut Reference, full: bool| {
        let mut commands = 0;
        s.stage(gs, full, |offset, data| {
            assert!(offset + data.len() <= GS_BUFFER_SIZE);
            commands += usize::from(data.len() == super::batch::RECORD_BYTES);
        });
        commands
    };
    assert_eq!(stage(&mut submission, &mut gs, true), 3);
    assert_eq!(submission.grid(), [2, 2]);
    assert_eq!(stage(&mut submission, &mut gs, false), 3);
    submission.commit();
    assert_eq!(stage(&mut submission, &mut gs, false), 0);
    flat_scene(&mut gs);
    assert_eq!(stage(&mut submission, &mut gs, false), 3);
    assert_eq!(stage(&mut Submission::default(), &mut gs, true), 6);
    gs.reset();
    assert_eq!(stage(&mut submission, &mut gs, false), 0);
    flat_scene(&mut gs);
    assert_eq!(stage(&mut submission, &mut gs, false), 3);
}

#[test]
fn field_mode_doubles_lines_without_crossing_into_next_buffer() {
    let mut gs = Reference::new().unwrap();
    gs.display[0] = 1;
    gs.display[2] = 3;
    gs.display[7] = 1 << 9;
    gs.display[8] = 3 << 44;
    let fb = Surface::frame(1 << 16);
    for (y, color) in [0xff, 0xff00, 0xff0000, 0xffffff].into_iter().enumerate() {
        gs.write(fb, 0, y, color);
    }
    for bob in [false, true] {
        let mut out = [0; 4];
        gs.scanout(&mut out, bob);
        assert_eq!(out, [0xffff0000, 0xffff0000, 0xff00ff00, 0xff00ff00]);
    }
}

#[test]
fn compiled_offsets_match_scalar_for_aliases_depth_and_wraparound() {
    for format in 0..64 {
        for width in [0, 1, 5, 63] {
            let s = Surface {
                format,
                width,
                base: 16371,
            };
            for y in 0..130 {
                for x in [0, 1, 7, 8, 15, 31, 32, 63, 64, 127, 128, 2047] {
                    assert_eq!(
                        s.address(x, y),
                        s.scalar_address(x, y),
                        "PSM {format}, {x},{y}"
                    );
                }
            }
        }
    }
}

#[test]
fn threaded_transfers_registers_interrupts_and_states_match_serial_execution() {
    use emu_common::state::{State, Stream};
    // Force the producer to recycle buffers before the first checkpoint.
    const WORDS: u64 = 768 * 513 / 2;
    let mut serial = Reference::new().unwrap();
    let mut threaded = Reference::new().unwrap();
    assert!(threaded.enable_threaded());
    let work = packet::packets_of(|gs| {
        gs.reg(0x50, (12 << 16 | 64) << 32);
        gs.reg(0x52, 768 | (513 << 32));
        gs.reg(0x53, 0);
        for i in 0..WORDS {
            gs.upload(i | (!i << 32));
        }
        flat_scene(gs);
    });
    let flat = packet::packets_of(flat_scene);
    for gs in [&mut serial, &mut threaded] {
        gs.packet(&work);
        gs.signal(0x60, 0xffffffff_00000041);
        gs.signal(0x61, 0);
        gs.signal(0x62, 0xffffffff_00000023);
        assert_eq!(gs.csr & 3, 3);
        assert_eq!(gs.siglbl, 0x2300000041);
    }
    assert!(threaded.raster.is_none());
    let snapshot = |gs: &mut Reference| {
        let mut bytes = vec![0; (4 << 20) + 4096];
        gs.state(&mut Stream::Write(&mut bytes)).unwrap();
        bytes
    };
    let expected = snapshot(&mut serial);
    assert!(snapshot(&mut threaded) == expected);
    for _ in 0..500 {
        threaded.packet(&flat);
    }
    threaded.state(&mut Stream::Read(&expected)).unwrap();
    assert!(snapshot(&mut threaded) == expected);
    for gs in [&mut serial, &mut threaded] {
        gs.reg(0x50, 12 << 16 | 64);
        gs.reg(0x53, 1);
    }
    for _ in 0..WORDS {
        assert_eq!(serial.download(), threaded.download());
    }
    for _ in 0..500 {
        threaded.packet(&flat);
    }
    threaded.reset();
    serial.reset();
    assert!(snapshot(&mut threaded) == snapshot(&mut serial));
}

#[test]
fn threaded_compute_stages_nonoverlapping_field_copies_and_replays_on_readback() {
    let mut gs = Reference::new().unwrap();
    assert!(gs.enable_threaded());
    gs.enable_compute();
    let tex = 64 | (2 << 14) | (7 << 26) | (6 << 30) | (1 << 35);
    let fb = Surface::frame(2 << 16);
    let src = Surface::texture(tex);
    for y in 0..64 {
        for x in 0..128 {
            gs.write(src, x, y, 0xaa000000 | (y * 128 + x) as u32);
        }
    }
    gs.packet(&packet::packets_of(|gs| {
        for _ in 0..3000 {
            gs.reg(0x0f, 0);
        }
        gs.reg(0x40, 2 | 121 << 16 | 1 << 32 | 29 << 48);
        gs.reg(0x4c, 2 << 16);
        gs.reg(0x14, 32);
        gs.reg(6, tex);
        gs.reg(0, 0x116);
        gs.reg(1, 0x73000000);
        gs.reg(3, 8 | (8 << 16));
        gs.reg(5, 0);
        gs.reg(3, 2056 | (1032 << 16));
        gs.reg(5, 2048 | (512 << 16));
    }));
    assert!(gs.raster.is_none());
    let mut submission = Submission::default();
    let mut record = [0u32; 16];
    submission.stage(&mut gs, true, |_, bytes| {
        if bytes.len() == super::batch::RECORD_BYTES {
            for (v, b) in record.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *v = u32::from_le_bytes(*b);
            }
        }
    });
    assert_eq!(submission.grid(), [8, 2]);
    assert_eq!(&record[11..15], &[tex as u32, 0, 0x20001, 0xffffff]);
    assert_eq!(gs.raster.as_ref().unwrap().raw_read(fb, 9, 10), 0);
    for y in 0..32 {
        for x in 0..128 {
            let expected = if (2..=121).contains(&x) && (1..=29).contains(&y) {
                0x73000000 | (y * 256 + x) as u32
            } else {
                0
            };
            assert_eq!(gs.read(fb, x, y), expected);
        }
    }
}

#[test]
fn blended_sprite_from_lower_pages_matches_scalar_through_a_later_wrap() {
    let mut gpu = Reference::new().unwrap();
    gpu.enable_compute();
    let mut scalar = Reference::new().unwrap();
    let frame = 511 | (1 << 16) | (0x00ff0000 << 32);
    let tex = (1 << 14) | (6 << 26) | (5 << 30);
    let fb = Surface::frame(frame);
    let src = Surface::texture(tex);
    for (gs, atst) in [(&mut gpu, 3), (&mut scalar, 11)] {
        for y in 0..32 {
            for x in 0..64 {
                gs.write(src, x, y, 0x7f808040 | (x as u32) << 8 | y as u32);
                gs.write(fb, x, y, 0x03070810);
            }
        }
        gs.reg(0x40, 63 << 16 | 63 << 48);
        gs.reg(0x4c, frame);
        gs.reg(0x4e, 1 << 32);
        gs.reg(0x4a, 1);
        gs.reg(0x42, 0x44);
        // Both ALWAYS and GEQUAL zero pass, but only ALWAYS can be deferred.
        gs.reg(0x47, 0x30000 | atst);
        gs.reg(0x14, 32);
        gs.reg(6, tex);
        gs.reg(8, 10 | (63 << 14) | (31 << 34));
        gs.reg(0, 0x156);
        gs.reg(1, 0x40808080);
        gs.reg(3, 8 | (8 << 16));
        gs.reg(5, 0);
        gs.reg(3, 1032 | (520 << 16));
        gs.reg(5, 1024 | (512 << 16));
    }
    let mut submission = Submission::default();
    submission.stage(&mut gpu, true, |_, _| {});
    assert_eq!(submission.grid(), [4, 2]);
    assert_eq!(gpu.raster.as_ref().unwrap().raw_read(fb, 0, 0), 0x03070810);
    assert_eq!(scalar.read(fb, 0, 0), 0xc0074428);
    // The next row of pages wraps from page 511 to the texture at page 0.
    for gs in [&mut gpu, &mut scalar] {
        gs.reg(0, 6);
        gs.reg(1, 0);
        gs.reg(5, 512 << 16);
        gs.reg(5, 1024 | (1024 << 16));
    }
    submission.stage(&mut gpu, true, |_, _| {});
    // A compute barrier orders the dependent draw without CPU replay.
    assert_eq!(submission.passes().len(), 2);
    assert_eq!(submission.grid(), [4, 2]);
    assert_eq!(gpu.debug_submission().1, submission.work().1);
    for y in 0..64 {
        for x in 0..64 {
            assert_eq!(gpu.read(fb, x, y), scalar.read(fb, x, y), "{x},{y}");
        }
    }
}

#[test]
fn scaled_copies_match_scalar_across_scissor_and_filter_modes() {
    let mut gpu = Reference::new().unwrap();
    gpu.enable_compute();
    let mut scalar = Reference::new().unwrap();
    let tex = (2 << 14) | (7 << 26) | (6 << 30) | (3 << 34);
    for (format, linear, blend) in [
        (0, 0, 0),
        (1, 32, 0),
        (0, 32, 64),
        (0, 1 | 64 | 16 << 32, 0),
        (1, 1 | 32 | 16 << 32, 0),
    ] {
        for (gs, test) in [(&mut gpu, 3), (&mut scalar, 11)] {
            let src = Surface::texture(tex);
            for y in 0..64 {
                for x in 0..128 {
                    gs.write(src, x, y, ((y * 128 + x) as u32).wrapping_mul(0x997bad15));
                }
            }
            gs.reg(0x40, 7 | 58 << 16 | 6 << 32 | 39 << 48);
            gs.reg(0x4c, 4 | 1 << 16 | format << 24 | 0x3000 << 32);
            gs.reg(0x42, 0x44);
            gs.reg(0x47, test);
            gs.reg(0x14, linear);
            gs.reg(6, tex);
            gs.reg(0, 0x116 | blend);
            gs.reg(3, 11 | 13 << 16);
            gs.reg(5, 32 | 48 << 16);
            gs.reg(3, 1604 | 788 << 16);
            gs.reg(5, 1024 | 768 << 16);
            gs.finish();
        }
        let mut submission = Submission::default();
        submission.stage(&mut gpu, true, |_, _| {});
        assert_eq!(submission.grid(), [4, 3]);
        let actual = gpu.raster.as_mut().unwrap();
        actual.checkpoint();
        let expected = scalar.raster.as_ref().unwrap();
        assert!(actual.vram.as_slice() == expected.vram.as_slice());
    }
}

#[test]
fn last_bilinear_tap_can_alias_target_or_require_clamp() {
    let mut submission = Submission::default();
    // The last row uses texels 31 and 32. Only the latter is on page one, so
    // that the row can wait until the others have replaced it.
    for (target, height, rows) in [(1, 6, vec![2, 1]), (2, 5, vec![2]), (2, 6, vec![2])] {
        let mut gs = Reference::new().unwrap();
        gs.enable_compute();
        gs.reg(0x40, 63 << 16 | 31 << 48);
        gs.reg(0x14, 32 | 64); // Both MMAG and MMIN use the outer tap.
        gs.reg(0, 0x116);
        gs.reg(0x4c, target | 1 << 16);
        gs.reg(6, 1 << 14 | 6 << 26 | height << 30 | 3 << 34);
        gs.reg(3, 8 | 9 << 16);
        gs.reg(5, 0);
        gs.reg(3, 1032 | 521 << 16);
        gs.reg(5, 1024 | 512 << 16);
        submission.stage(&mut gs, true, |_, _| {});
        let grids: Vec<u32> = submission.passes().iter().map(|pass| pass[3]).collect();
        let expected: Vec<u32> = rows.iter().map(|rows| 4 | rows << 16).collect();
        assert_eq!(grids, expected);
    }
}

#[test]
fn compute_rejects_feedback_and_wraps_out_of_bounds_texture_samples() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    gs.reg(0x40, 127 << 16 | 127 << 48);
    gs.reg(0x4c, 2 << 16);
    gs.reg(0x14, 32 | 64); // Both MMAG and MMIN use the outer tap.
    gs.reg(0, 0x116);
    let tex = (2 << 14) | (7 << 26) | (6 << 30) | (1 << 35);
    let draw = |gs: &mut Reference, base: u64, bias: u64| {
        gs.reg(6, tex | base);
        gs.reg(3, bias | (bias << 16));
        gs.reg(5, 0);
        gs.reg(3, (1024 + bias) | ((512 + bias) << 16));
        gs.reg(5, 1024 | (512 << 16));
        gs.finish();
    };
    let mut submission = Submission::default();
    // With a bias of nine, the last column also uses texel 64. The page of
    // that texel wraps to the target.
    for (base, bias) in [(0, 8), (16352, 9)] {
        draw(&mut gs, base, bias);
        submission.stage(&mut gs, true, |_, _| {});
        assert_eq!(submission.grid(), [0; 2]);
    }
    // The pitch includes a second column, which the draw never samples in
    // the first case and never writes in the second.
    for base in [16352, 32] {
        draw(&mut gs, base, 8);
        submission.stage(&mut gs, true, |_, _| {});
        assert_eq!(submission.grid(), [4, 2]);
    }
    draw(&mut gs, 64, 7);
    submission.stage(&mut gs, true, |_, _| {});
    assert_eq!(submission.grid(), [4, 2]);
    draw(&mut gs, 64, 8);
    // A later solid sprite must wait for the pending texture reads.
    gs.reg(0, 6);
    gs.reg(5, (32 * 16) << 16);
    gs.reg(5, 1024 | (1024 << 16));
    submission.stage(&mut gs, true, |_, _| {});
    // A compute barrier orders the dependent draw without CPU replay.
    let passes = submission.passes();
    assert_eq!(passes.len(), 2);
    assert_eq!(submission.grid(), [4, 2]);
    assert_eq!(passes.iter().map(|pass| pass[1]).sum::<u32>(), 5);
}

#[test]
fn sprite_alpha_blocks_and_16_bit_copies_match_individual_pixels() {
    let mut fast = Reference::new().unwrap();
    let mut scalar = Reference::new().unwrap();
    for gs in [&mut fast, &mut scalar] {
        let r = gs.raster.as_mut().unwrap();
        for (i, v) in r.vram.as_mut_slice().iter_mut().enumerate() {
            *v = (i ^ (i >> 3) ^ (i >> 11)) as u8;
        }
        r.dirty.0.fill(0);
    }
    // Clip to a nonzero block origin and wrap from page 511 to page 0.
    for (src, dst, mask, dither, texa, pabe) in [
        (2, 0, 0x50000000, 0, 0x3800000038, 0),
        (10, 0, 0, 0, 0x8000000080, 0),
        (2, 0, 0, 0, 0x8000000020, 0),
        (2, 0, 0, 0, 0x3800000038, 1),
        (0, 2, 0, 0, 0, 0),
        (0, 10, 0, 0, 0, 0),
        (0, 2, 0x00ff0000, 1, 0, 0),
    ] {
        for (gs, test) in [(&mut fast, 0x30000), (&mut scalar, 0x3000b)] {
            gs.reg(0, if dst == 0 { 0x156 } else { 0x116 });
            gs.reg(0x40, 8 | 71 << 16 | 8 << 32 | 71 << 48);
            gs.reg(0x4c, 511 | 2 << 16 | dst << 24 | mask << 32);
            gs.reg(0x47, test);
            gs.reg(0x42, 0x64);
            gs.reg(0x49, pabe);
            gs.reg(0x45, dither);
            gs.reg(0x44, 0x123456789abcdeff);
            gs.reg(6, 2 << 14 | src << 20 | 7 << 26 | 7 << 30 | 1 << 34);
            gs.reg(0x14, 32);
            gs.reg(0x3b, texa);
            gs.reg(1, 0x80808080);
            gs.reg(3, 8 | 8 << 16);
            gs.reg(5, 0);
            gs.reg(3, 1288 | 1288 << 16);
            gs.reg(5, 1280 | 1280 << 16);
        }
        let a = fast.raster.as_ref().unwrap();
        let b = scalar.raster.as_ref().unwrap();
        assert!(a.vram.as_slice() == b.vram.as_slice(), "{src} -> {dst}");
        assert_eq!(a.dirty.0, b.dirty.0);
    }
}

#[test]
fn sprite_spans_and_depth_clears_match_scalar_writes_with_feedback() {
    let mut fast = Reference::new().unwrap();
    let mut reference = Reference::new().unwrap();
    for gs in [&mut fast, &mut reference] {
        let r = gs.raster.as_mut().unwrap();
        for (i, byte) in r.vram.as_mut_slice().iter_mut().enumerate() {
            *byte = (i ^ (i >> 4) ^ (i >> 13)) as u8;
        }
        r.dirty.0.fill(0);
    }
    for (prim, src, dst, mask, alpha, clamp) in [
        (0x156, 0, 0, 0xff000000, 0x44, 0),
        (0x156, 2, 0, 0, 0x4000000064, 5),
        (0x156, 1, 0, 0, 0x54, 0x8203a),
        (0x156, 19, 1, 0, 0x44, 15),
        (0x116, 0, 2, 0, 0, 5),
        (0x156, 27, 0, 0xffffff, 0x44, 0),
        (0x46, 0, 0, 0, 0xff0000002a, 0),
        (6, 0, 1, 0xffffffff, 0, 0),
    ] {
        for (gs, force_scalar) in [(&mut fast, 0), (&mut reference, 3)] {
            gs.reg(0, prim);
            gs.reg(0x40, 0x00410003_00870005);
            gs.reg(0x4c, 511 | 3 << 16 | dst << 24 | mask << 32);
            gs.reg(0x4e, 511 | 1 << 24 | u64::from(prim & 16 != 0) << 32);
            gs.reg(0x47, 0x30000 | force_scalar);
            gs.reg(0x42, alpha);
            gs.reg(0x45, 1);
            gs.reg(0x44, 0x123456789abcdeff);
            gs.reg(
                6,
                (511 * 32) | (3 << 14) | src << 20 | 8 << 26 | 7 << 30 | 1 << 34,
            );
            gs.reg(8, clamp);
            gs.reg(0x14, 32);
            gs.reg(0x3b, 0x8000008010);
            gs.reg(1, 0x80808080);
            gs.reg(3, 2291 | 880 << 16);
            gs.reg(5, (70 << 20) | (142 << 4) | 5);
            gs.reg(3, 24 | 8 << 16);
            gs.reg(5, 1 | 0x7abcde << 32);
        }
        let a = fast.raster.as_ref().unwrap();
        let b = reference.raster.as_ref().unwrap();
        assert!(
            a.vram.as_slice() == b.vram.as_slice(),
            "prim {prim:x} format {src}"
        );
        assert_eq!(a.dirty.0, b.dirty.0);
    }
}

#[test]
fn scanout_matches_per_pixel_mix_across_fields_and_odd_rows() {
    check_display_mix::<7>(62);
    check_display_mix::<64>(48);
    check_display_mix::<80>(2032);
}

fn check_display_mix<const W: usize>(ox: u64) {
    let mut gs = Reference::new().unwrap();
    const H: usize = 5;
    gs.display[8] = ((W - 1) as u64) << 32 | ((H - 1) as u64) << 44;
    gs.display[10] = gs.display[8];
    gs.display[14] = 0x735129;
    for format in [0, 1, 2, 10] {
        gs.display[7] = 511 | (2 << 9) | (format << 15) | (ox << 32) | (30 << 43);
        gs.display[9] = 9 | (3 << 9) | (format << 15) | ((ox % 64 + 64) << 32) | (62 << 43);
        let mut colors = [[[0; W]; 6]; 2];
        for (i, rows) in colors.iter_mut().enumerate() {
            let d = gs.display[7 + 2 * i];
            let fb = Surface::display(d);
            for (y, row) in rows.iter_mut().enumerate() {
                for (x, color) in row.iter_mut().enumerate() {
                    let sx = x + (d >> 32) as usize % 2048;
                    let sy = y + (d >> 43) as usize % 2048;
                    let raw = (i * 87 + x * 13 + y + 7) as u32;
                    gs.write(fb, sx, sy, raw.wrapping_mul(0x2357abc1));
                    *color = expand(gs.read(fb, sx, sy), fb);
                }
            }
        }
        for mode in [0, 1, 3] {
            gs.display[2] = mode;
            for (bob, parity) in [(false, 0), (true, 0), (true, 1)] {
                gs.csr = parity << 13;
                for enable in 0..4 {
                    for flags in [0, 32, 128, 160] {
                        for mix in [0, 71, 255] {
                            gs.display[0] = enable | flags | (mix << 8);
                            let mut out = vec![0; W * H + 1];
                            gs.scanout(&mut out, bob);
                            assert_eq!(out[W * H], 0);
                            for (i, &pixel) in out[..W * H].iter().enumerate() {
                                let (x, y) = (i % W, i / W);
                                let sy = match mode {
                                    3 => y / 2,
                                    1 if bob => y & !1 | parity as usize,
                                    _ => y,
                                };
                                let a = colors[0][sy][x];
                                let b = if enable & 2 == 0 {
                                    0x735129
                                } else {
                                    colors[1][sy][x]
                                };
                                let c = if enable & 1 == 0 {
                                    b
                                } else if enable & 2 == 0 && flags & 128 == 0 {
                                    a
                                } else {
                                    let b = if flags & 128 != 0 { 0x735129 } else { b };
                                    let alpha = if flags & 32 != 0 { mix as u32 } else { a >> 24 };
                                    channels(|l| {
                                        (channel(a, l) * alpha + channel(b, l) * (255 - alpha))
                                            / 255
                                    })
                                };
                                assert_eq!(pixel, 0xff000000 | (c.swap_bytes() >> 8));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn image_groups_preserve_unwritten_bits_and_match_streaming_uploads() {
    let mut a = Reference::new().unwrap();
    let mut b = Reference::new().unwrap();
    let fast = a.raster.as_mut().unwrap();
    let slow = b.raster.as_mut().unwrap();
    let mut seed = 0x1321_f104_5152_aaadu64;
    for format in [0, 1, 2, 10, 19, 20, 27, 36, 44, 48, 49, 50, 58] {
        // A non-page-aligned base near VRAM's end exercises page crossing,
        // depth XOR, and wrapping. Fill unused bytes before partial writes.
        for r in [&mut *fast, &mut *slow] {
            r.vram.as_mut_slice().fill(0xa5);
            r.regs[0x50] = (0x3fff | 3 << 16 | format << 24) << 32;
        }
        let dst = Surface::transfer(fast.regs[0x50] >> 32);
        for (x, y, w, h, held) in [
            (0, 0, 128, 128, 0),
            (16, 16, 64, 8, 8),
            (2016, 2045, 64, 11, 0),
            (1, 2, 48, 5, 0),
            (10, 17, 19, 6, 0),
            (0, 3, 1, 1, 0),
            (4, 11, 0, 3, 0),
            (0, 0, 64, 0, 0),
        ] {
            for r in [&mut *fast, &mut *slow] {
                r.regs[0x51] = (x | y << 16) << 32;
                r.regs[0x52] = w | h << 32;
                r.reg(0x53, 0);
                r.dirty.0.fill(0);
                if held != 0 {
                    // Resume a partial IMAGE word after a format change.
                    r.held = held;
                    r.pack = 0xc3;
                }
            }
            for _ in 0..((w * h) as usize * dst.bits()).div_ceil(64) + 2 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                fast.upload(seed);
                slow.upload_partial(dst, seed);
                assert_eq!(
                    (fast.cursor, fast.held, fast.pack),
                    (slow.cursor, slow.held, slow.pack)
                );
            }
            assert_eq!(fast.dirty.0, slow.dirty.0);
            assert!(
                fast.vram.as_slice() == slow.vram.as_slice(),
                "format {format:x} at {x},{y} width {w}"
            );
        }
    }
}

/// Every storage format that a transfer can name, and one it cannot.
const TRANSFER_FORMATS: [u64; 14] = [0, 1, 2, 10, 19, 20, 27, 36, 44, 48, 49, 50, 58, 5];

/// Treat every page without unsent host writes as one that the device may
/// still write, so that the next transfer to it goes to the device.
fn hold_memory_on_device(gs: &mut Reference) {
    let r = gs.raster.as_mut().unwrap();
    r.gpu_unmirrored = r.dirty.0.map(|unsent| !unsent);
}

#[test]
fn staged_image_data_matches_streaming_uploads_in_every_format() {
    let device = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(SoftGpu::new()));
    let mut cpu = Reference::new().unwrap();
    let mut seed = 0x5bd1_e995_9e37_79b9u64;
    for format in TRANSFER_FORMATS {
        for (base, x, y, w, h) in [
            (0x3fffu64, 0u64, 0u64, 128u64, 128u64),
            (0x3fff, 2032, 5, 32, 11),
            (0x3fff, 16, 2045, 32, 11),
            (0x1234, 2016, 7, 64, 3),
            (0, 8, 5, 16, 9),
            (32, 16, 3, 24, 4),
            (7, 1, 2, 48, 5),
            (0x3fe0, 10, 17, 19, 6),
            (1, 0, 3, 1, 1),
            (2, 4, 11, 0, 3),
        ] {
            for gs in [&mut gpu, &mut cpu] {
                let r = gs.raster.as_mut().unwrap();
                r.batch.clear();
                r.vram.as_mut_slice().fill(0xa5);
                r.dirty.0.fill(0);
                gs.reg(0x50, (base | 3 << 16 | format << 24) << 32);
                gs.reg(0x51, (x | y << 16) << 32);
                gs.reg(0x52, w | h << 32);
                gs.reg(0x53, 0);
            }
            hold_memory_on_device(&mut gpu);
            let dst = Surface::transfer(base | 3 << 16 | format << 24);
            let words = ((w * h) as usize * dst.bits()).div_ceil(64);
            let mut left = words + 2;
            while left != 0 {
                let count = left.min(1 + (seed >> 60) as usize);
                left -= count;
                let mut data = Vec::new();
                for _ in 0..count {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    data.extend(seed.to_le_bytes());
                    cpu.upload(seed);
                }
                gpu.settled().image(data.as_chunks().0);
                let state = |gs: &Reference| {
                    let r = gs.raster.as_ref().unwrap();
                    (r.cursor, r.held, r.pack)
                };
                assert_eq!(state(&gpu), state(&cpu), "format {format:#x}");
            }
            let mut device = device.lock().unwrap();
            let mut s = Submission::default();
            let mut sent = Vec::new();
            s.stage(&mut gpu, true, |offset, bytes| {
                sent.push(bytes.len());
                device.buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
            });
            let passes = s.work().1.len();
            assert_eq!(passes, usize::from(w * h != 0), "format {format:#x}");
            // The two words past the end of the rectangle are not queued.
            assert!(words == 0 || sent.contains(&(8 * words)), "{sent:?}");
            device.run(&s);
            assert!(
                device.memory() == cpu.debug_vram(),
                "format {format:#x} base {base:#x} at {x},{y} size {w}x{h}"
            );
        }
    }
}

/// A frontend that can lose its device keeps the batch after a submission.
/// The next one must carry only the IMAGE words that arrived since.
#[test]
fn a_kept_batch_sends_the_rest_of_a_transfer_once() {
    let device = SoftGpu::new();
    let mut device = device.lock().unwrap();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(SoftGpu::new()));
    let mut cpu = Reference::new().unwrap();
    for gs in [&mut gpu, &mut cpu] {
        gs.raster.as_mut().unwrap().dirty.0.fill(0);
        gs.reg(0x50, (5 | 2 << 16 | 19 << 24) << 32);
        gs.reg(0x51, (3 | 9 << 16) << 32);
        gs.reg(0x52, 40 | 50 << 32);
        gs.reg(0x53, 0);
    }
    hold_memory_on_device(&mut gpu);
    let mut s = Submission::default();
    let mut sent = Vec::new();
    // 250 IMAGE words. The cuts fall inside rows and blocks.
    let cuts = [0, 1, 77, 78, 250];
    for (i, range) in cuts.windows(2).enumerate() {
        for word in range[0]..range[1] {
            let v = (word as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            gpu.upload(v);
            cpu.upload(v);
        }
        // Stage twice, as after a dropped frame.
        for _ in 0..2 {
            sent.clear();
            s.stage(&mut gpu, i == 0, |offset, bytes| {
                sent.push((offset, bytes.len()));
                device.buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
            });
        }
        assert_eq!(s.work().1.len(), 1);
        assert!(
            sent.iter()
                .any(|&(_, len)| len == 8 * (range[1] - range[0]))
        );
        device.run(&s);
        s.commit();
        assert!(
            device.memory() == cpu.debug_vram(),
            "after word {}",
            range[1]
        );
    }
    // A new device gets the whole transfer.
    let device = SoftGpu::new();
    device.lock().unwrap().restage(&mut s, &mut gpu);
    assert!(device.lock().unwrap().memory() == cpu.debug_vram());
}

/// One device takes a pass in three parts. The next one gets it whole, so
/// that entries from different parts follow each other.
#[test]
fn a_new_device_takes_transfers_that_another_had_in_parts() {
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(SoftGpu::new()));
    gpu.raster.as_mut().unwrap().dirty.0.fill(0);
    let mut cpu = Reference::new().unwrap();
    hold_memory_on_device(&mut gpu);
    let mut s = Submission::default();
    let first = SoftGpu::new();
    for part in 0..3 {
        // Each transfer to the block leaves a part of the one before.
        for i in 0..3 {
            for gs in [&mut gpu, &mut cpu] {
                send(gs, 1 << 16, [i, 2 * part], [8 - i, 4], 3 * part + i);
            }
        }
        let mut first = first.lock().unwrap();
        s.stage(&mut gpu, part == 0, |offset, bytes| {
            first.buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
        });
        first.run(&s);
        s.commit();
    }
    let second = SoftGpu::new();
    second.lock().unwrap().restage(&mut s, &mut gpu);
    for (device, followers) in [(first, 3 * 2), (second, 8)] {
        let device = device.lock().unwrap();
        assert!(device.memory() == cpu.debug_vram());
        assert_eq!(device.followers, followers);
    }
}

#[test]
fn only_transfers_with_distinct_addresses_go_to_the_device() {
    let mut gs = Reference::new().unwrap();
    gs.attach_backend(Box::new(SoftGpu::new()));
    let mut next = random(0x1f83_d9ab_fb41_bd6b);
    // The last transfer that covered each nibble of local memory, and the
    // last cell of the page grid that each page appeared in.
    let mut pixels = vec![0u16; 8 << 20];
    let mut pages = [(0u16, (0, 0)); 512];
    let mut refused = 0;
    for i in 1..=1500u16 {
        let format = TRANSFER_FORMATS[(next() % 14) as usize];
        let edge = |v: u64| {
            if v.is_multiple_of(8) {
                2048 - v / 8 % 200
            } else {
                v / 8 % 200
            }
        };
        let (x, y) = (edge(next()) & 2047, edge(next()) & 2047);
        let (w, h) = (1 + next() % 300, 1 + next() % 100);
        let dst = (next() % 16384) | ((next() % 6) << 16) | format << 24;
        gs.reg(0x50, dst << 32);
        gs.reg(0x51, (x | y << 16) << 32);
        gs.reg(0x52, w | h << 32);
        gs.reg(0x53, 0);
        gs.raster.as_mut().unwrap().dirty.0.fill(0);
        hold_memory_on_device(&mut gs);
        gs.upload(0);
        let queued = gs.raster.as_ref().unwrap().batch.gpu_transfer;
        let s = Surface::transfer(dst);
        let (mut distinct, mut distinct_pages) = (true, true);
        for n in 0..w * h {
            let at = |start, offset| ((start + offset) & 2047) as usize;
            let (px, py) = (at(x, n % w), at(y, n / w));
            let (word, shift, _) = s.address(px, py);
            distinct &= core::mem::replace(&mut pixels[word * 8 + shift / 4], i) != i;
            let cell = (px / s.page().0, py / s.page().1);
            let page = &mut pages[(s.base / 32 + cell.1 * s.pitch() + cell.0) % 512];
            distinct_pages &= page.0 != i || page.1 == cell;
            *page = (i, cell);
        }
        // A refusal costs time only. The check compares whole pages, and it
        // may also refuse a rectangle that wraps.
        let case = format!("{dst:#x} at {x},{y} size {w}x{h}");
        assert!(distinct || !queued, "{case}");
        assert!(
            queued || !distinct_pages || x + w > 2048 || y + h > 2048,
            "{case}"
        );
        refused += usize::from(!queued);
    }
    assert!((150..1350).contains(&refused), "{refused}");
}

/// Queue a transfer of pseudorandom data.
fn send(gs: &mut Reference, dst: u64, [x, y]: [u64; 2], [w, h]: [u64; 2], seed: u64) {
    gs.reg(0x50, dst << 32);
    gs.reg(0x51, (x | y << 16) << 32);
    gs.reg(0x52, w | h << 32);
    gs.reg(0x53, 0);
    let mut next = random(seed);
    for _ in 0..((w * h) as usize * Surface::transfer(dst).bits()).div_ceil(64) {
        gs.upload(next());
    }
}

#[test]
fn a_transfer_that_exceeds_a_batch_limit_starts_another_batch() {
    // Transfers, format, size and blocks between their bases, and whether a
    // draw into the first page or one that samples it precedes each.
    for (count, format, size, step, draw) in [
        (4097, 0, [2, 1], 1, None),     // Descriptors.
        (2, 0, [1024, 1024], 0, None),  // IMAGE words.
        (2, 36, [1024, 1024], 0, None), // Blocks.
        (64, 19, [16, 16], 0, Some(sprite as fn(&mut Reference, u64))), // Passes.
        (
            255,
            19,
            [16, 16],
            0,
            Some(|gs, page| copy_page(gs, page, 300)),
        ), // Maps.
    ] {
        let backend = SoftGpu::new();
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
        let mut cpu = Reference::new().unwrap();
        for gs in [&mut gpu, &mut cpu] {
            gs.raster.as_mut().unwrap().dirty.0.fill(0);
        }
        hold_memory_on_device(&mut gpu);
        for i in 0..count {
            assert_eq!(backend.lock().unwrap().batches.len(), 0, "{count}: {i}");
            for gs in [&mut gpu, &mut cpu] {
                if let Some(draw) = draw {
                    draw(gs, 0);
                }
                send(gs, (i * step) | (16 << 16) | format << 24, [0; 2], size, i);
            }
        }
        assert_eq!(backend.lock().unwrap().batches.len(), 1, "{count}");
        assert!(gpu.checkpoint_vram());
        assert_eq!(backend.lock().unwrap().batches.len(), 2, "{count}");
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{count}");
    }
}

/// A pixel beyond the width of its buffer has the address of one further down.
/// Two draws can meet there, each without a pixel that meets another of its
/// own. A pass keeps no order between them, even with a small draw after the
/// first one.
#[test]
fn draws_that_wrap_into_each_other_take_two_passes() {
    // Formats of color and depth, and height of the page where two pixels
    // share an address.
    for (format, depth, rows) in [(0, None, 32), (10, None, 64), (2, Some(1), 32)] {
        for (wide, passes) in [(true, 2), (false, 1)] {
            let scene = |gs: &mut Reference| {
                gs.reg(0x40, 2047 << 16 | 2047 << 48);
                gs.reg(0x4c, 4 | 1 << 16 | format << 24);
                gs.reg(
                    0x4e,
                    8 | depth.unwrap_or(0) << 24 | u64::from(depth.is_none()) << 32,
                );
                gs.reg(0x47, if depth.is_some() { 5 << 16 } else { 3 << 16 });
                // The last one also adds what it finds there.
                gs.reg(0x42, 0x68 | 128 << 32);
                gs.reg(0, 6 | 64);
                let left = if wide { 64 } else { 0 };
                for (left, top, [width, height], color, z) in [
                    (left, 0, [48, rows], 0x8012_3456, 9),
                    (0, 0, [16, 8], 0x8065_4321, 7),
                    (0, rows, [48, rows], 0x80ab_cdef, 5),
                ] {
                    gs.reg(1, color);
                    gs.reg(5, (left * 16) | (top * 16) << 16 | z << 32);
                    let [right, bottom] = [left + width, top + height].map(|v| v * 16);
                    gs.reg(5, right | bottom << 16 | z << 32);
                }
            };
            let mut cpu = Reference::new().unwrap();
            scene(&mut cpu);
            for (name, backend, _) in backends() {
                let mut gpu = Reference::new().unwrap();
                gpu.attach_backend(backend);
                scene(&mut gpu);
                let batch = &gpu.raster.as_ref().unwrap().batch;
                assert_eq!(batch.records().len(), 3);
                assert_eq!(batch.passes().len(), passes, "format {format}, {wide}");
                assert!(gpu.debug_vram() == cpu.debug_vram(), "{name}");
            }
        }
    }
}

/// A draw can sample the high byte of the 24-bit depth pages it writes. The
/// pass then has a copy of those pages, which a transfer must not change.
#[test]
fn a_transfer_into_a_texture_above_depth_ends_the_pass() {
    let scene = |gs: &mut Reference, round: u64| {
        // A submission of its own, so that each round uses other regions.
        gs.reg(0x4c, 100 | 1 << 16);
        gs.reg(0x4e, 1 << 32);
        gs.reg(0, 6);
        gs.reg(5, 0);
        gs.reg(5, 256 | 256 << 16);
        gs.checkpoint();
        // Depth and texture share page 4. The color buffer has pages 0 and 1.
        send(gs, 128 | 1 << 16, [0; 2], [64, 32], 3 * round);
        send(gs, 256 | 8 << 16, [0; 2], [512, 32], 3 * round + 1);
        gs.checkpoint();
        hold_memory_on_device(gs);
        gs.reg(0x40, 127 << 16 | 31 << 48);
        gs.reg(0x47, 0x30000);
        gs.reg(0x4e, 4 | 1 << 24);
        gs.reg(
            6,
            128 | 1 << 14 | 27 << 20 | 6 << 26 | 5 << 30 | 1 << 34 | 1 << 35 | 256 << 37,
        );
        for (page, x) in [(0, 0), (0, 64)] {
            gs.reg(0x4c, page | 2 << 16);
            gs.reg(0, 6 | 16 | 256);
            gs.reg(3, 0);
            gs.reg(5, x * 16);
            gs.reg(3, 1024 | 512 << 16);
            gs.reg(5, (x * 16 + 1024) | 512 << 16 | 77 << 32);
            // The second sprite must sample this data.
            send(
                gs,
                128 | 1 << 16 | 27 << 24,
                [0; 2],
                [64, 32],
                3 * round + 2,
            );
        }
    };
    let backend = SoftGpu::new();
    let mut backends: Vec<Box<dyn GsBackend>> = vec![Box::new(std::sync::Arc::clone(&backend))];
    for (_, make) in devices() {
        backends.push(Box::new(make()));
    }
    for device in backends {
        let mut cpu = Reference::new().unwrap();
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(device);
        for round in 0..2 * REGIONS as u64 {
            scene(&mut cpu, round);
            scene(&mut gpu, round);
            assert!(gpu.raster.as_ref().unwrap().batch.gpu_transfer);
            assert!(gpu.checkpoint_vram());
            assert!(gpu.debug_vram() == cpu.debug_vram(), "round {round}");
        }
    }
    assert!(backend.lock().unwrap().batches.len() > 1);
}

#[test]
fn losing_the_device_inside_a_transfer_keeps_every_pixel() {
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    let mut cpu = Reference::new().unwrap();
    backend.lock().unwrap().lost = true;
    for gs in [&mut gpu, &mut cpu] {
        // A transfer into the page of a pending sprite is device work. The
        // next sprite there needs it done, so each takes a pass until none is
        // left.
        for i in 0..70 {
            sprite(gs, 0);
            send(gs, 1 << 16 | 1 << 24, [i % 5, i % 3], [11, 9], i);
        }
    }
    assert!(gpu.raster.as_ref().unwrap().backend.is_none());
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

/// The CPU replaces a page that a draw samples, and a transfer then covers a
/// part of it before the next draw. Both must survive the device, in order.
#[test]
fn losing_the_device_after_a_copy_and_a_transfer_keeps_both() {
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    let mut cpu = Reference::new().unwrap();
    fill_with_noise([&mut gpu, &mut cpu]);
    gpu.checkpoint();
    backend.lock().unwrap().lost = true;
    for gs in [&mut gpu, &mut cpu] {
        copy_page(gs, 9, 8);
        // Page 20 to page 9, on the CPU.
        gs.reg(0x50, 640 | 1 << 16 | (288 | 1 << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, 64 | 32 << 32);
        gs.reg(0x53, 2);
        // Half of page 8 and half of page 9. The device has the first.
        send(gs, 256 | 2 << 16, [32, 0], [64, 16], 3);
    }
    assert!(gpu.raster.as_ref().unwrap().batch.gpu_transfer);
    for gs in [&mut gpu, &mut cpu] {
        copy_page(gs, 9, 10);
    }
    assert!(gpu.debug_vram() == cpu.debug_vram());
    assert!(!gpu.has_backend());
}

/// SplitMix64.
pub(super) fn random(mut seed: u64) -> impl FnMut() -> u64 {
    move || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// A small draw with random state. Its surfaces share a few pages, so it
/// often samples its own target or has color and depth in the same page.
pub(super) struct RandomDraw {
    registers: Vec<(usize, u64)>,
    /// Page, width, format and mask of FRAME, then page and format of ZBUF.
    pub targets: [u64; 6],
    pub context: usize,
    pub kind: u64,
    pub corners: [Vertex; 3],
}

impl RandomDraw {
    /// Draw to the targets of an earlier draw, or to others.
    pub fn new(next: &mut impl FnMut() -> u64, targets: Option<[u64; 6]>) -> Self {
        let mut pick = |n: u64| (next() >> 8) % n;
        let context = pick(2) as usize;
        let kind = [0, 1, 2, 3, 3, 4, 5, 6, 6, 6, 6, 6][pick(12) as usize];
        let mut prim = kind | (context as u64) << 9;
        for bit in [8, 32, 64] {
            prim |= if pick(3) == 0 { bit } else { 0 };
        }
        prim |= if pick(6) == 0 { 0 } else { 16 };
        let fixed = pick(2) == 0;
        prim |= u64::from(fixed) << 8;

        let targets = targets.unwrap_or_else(|| {
            let page = pick(24);
            [
                page,
                1 + pick(4),
                [0, 1, 2, 10, 48, 49, 50, 58][pick(8) as usize],
                [0, 0, 0xff00_0000, 0xff_ffff, 0x30f0_f0f0, 0xffff_ffff][pick(6) as usize],
                if pick(3) == 0 { page } else { pick(24) },
                [0, 1, 2, 10][pick(4) as usize],
            ]
        });
        let [page, width, format, mask, depth_page, depth_format] = targets;
        // GREATER, GEQUAL and ALWAYS pass more often than NEVER.
        let mut test = [0, 1, 1, 2, 3][pick(5) as usize] << 17;
        test |= if pick(4) == 0 { 0 } else { 1 << 16 };
        test |= if pick(2) == 0 { 0 } else { pick(1 << 16) };

        // Half of the lookups follow the target pixel by pixel, or the depth
        // buffer.
        let own = pick(2) == 0;
        let (base, tex_width, tex_format) = if own {
            let (page, format) = if pick(3) == 0 {
                (depth_page, depth_format | 48)
            } else {
                (page, format)
            };
            let share = if format & 15 < 2 {
                [format, format & 48, format & 48 | 1, 27, 36, 44][pick(6) as usize]
            } else {
                format
            };
            (32 * (page + pick(3) / 2), width, share)
        } else {
            let base = pick(24 * 32) & if pick(2) == 0 { 0x3fe0 } else { 0x3fff };
            (base, 1 + pick(4), TRANSFER_FORMATS[pick(14) as usize])
        };
        let log = [(); 2].map(|()| if own { 7 + pick(2) } else { 4 + pick(5) });
        let row = pick(4) == 0;
        let palette = match pick(6) {
            0 => 0x3fe0 + pick(32),
            1 => 32 * page + pick(64),
            2 => 32 * depth_page + pick(64),
            _ => pick(24 * 32),
        };
        let palette_format = if row {
            1 << 4 | 2
        } else {
            [0, 0, 2, 10][pick(4) as usize]
        };
        let tex = base
            | tex_width << 14
            | tex_format << 20
            | log[0] << 26
            | log[1] << 30
            | pick(8) << 34
            | palette << 37
            | palette_format << 51
            | pick(32) << 56;
        let mode = if pick(2) == 0 { 5 } else { pick(16) };
        let clamp = (0..4).fold(mode, |v, i| v | pick(256) << (4 + 10 * i));
        let (left, top) = (pick(2) * pick(24), pick(2) * pick(24));
        let (across, down) = (pick(96), pick(96));
        let scissor = left | (left + across) << 16 | top << 32 | (top + down) << 48;
        let registers = vec![
            (0x1a, 1),
            (0, prim),
            (0x18 + context, 0x8000 | 0x8000 << 32),
            (0x40 + context, scissor),
            (
                0x4c + context,
                page | width << 16 | format << 24 | mask << 32,
            ),
            (
                0x4e + context,
                depth_page | depth_format << 24 | pick(2) << 32,
            ),
            (0x47 + context, test),
            (0x42 + context, pick(256) | pick(256) << 32),
            (0x4a + context, pick(4) / 3),
            (6 + context, tex),
            (8 + context, clamp),
            // One uniform filter so that the oracle can derive a single footprint.
            (0x14 + context, 1 | 1 << 43 | pick(2) << 5),
            (0x1c, (1 + pick(4)) | (pick(16) << 6) | pick(64) << 12),
            (0x22, [0, 0, 0, 0, 0, 0, 2, 3][pick(8) as usize]),
            (0x3b, pick(256) | pick(2) << 15 | pick(256) << 32),
            (0x3d, pick(1 << 24)),
            (0x44, pick(1 << 48)),
            (0x45, pick(4) / 3),
            (0x46, pick(2)),
            (0x49, pick(4) / 3),
        ];

        let grid = pick(2) == 0;
        let origin = [(); 2].map(|()| 16 * pick(24) as i32 - 128);
        let size = 128 + 16 * pick(80);
        let scale = [8, 16, 16, 32, 40][pick(5) as usize];
        let shift = [(); 2].map(|()| [0, 8, 24, 136, 264, 520][pick(6) as usize]);
        let flat = pick(2) == 0;
        let q = [1.0, 1.0, 0.5, 0.5, 1.7, 1.7, 1.7, 0.0][pick(8) as usize];
        let color = pick(1 << 32) as u32;
        let depth = pick(1 << 32) as u32;
        let corners = [(); 3].map(|()| {
            let [x, y] = origin.map(|start| {
                let at = start + pick(size) as i32;
                if grid { at & !15 } else { at }
            });
            let at = [x, y];
            let uv: [u16; 2] = core::array::from_fn(|i| {
                if own {
                    ((at[i] * scale / 16 + shift[i]).max(0) & 16383) as u16
                } else {
                    pick(16 << log[i]) as u16
                }
            });
            let q = if flat {
                q
            } else {
                // A quarter of them have both signs in one triangle.
                (0.5 + pick(256) as f32 / 64.0) * if pick(8) == 0 { -1.0 } else { 1.0 }
            };
            // Dividing by a Q of zero gives zero or either infinity.
            let factor = if q == 0.0 { pick(3) as f32 - 1.0 } else { q };
            let mut stq = [0, 1].map(|i| f32::from(uv[i]) / (16u32 << log[i]) as f32 * factor);
            if pick(60) == 0 {
                stq[1] = [f32::NAN, f32::INFINITY][pick(2) as usize];
            }
            Vertex {
                x,
                y,
                z: if pick(2) == 0 {
                    depth
                } else {
                    pick(1 << 32) as u32
                },
                rgba: if pick(2) == 0 {
                    color
                } else {
                    pick(1 << 32) as u32
                },
                uv,
                stq: [stq[0].to_bits(), stq[1].to_bits(), q.to_bits()],
                fog: pick(256) as u8,
            }
        });
        Self {
            registers,
            targets,
            context,
            kind,
            corners,
        }
    }

    pub fn vertices(&self) -> &[Vertex] {
        &self.corners[..match self.kind {
            0 => 1,
            1 | 2 | 6 => 2,
            _ => 3,
        }]
    }

    pub fn set(&self, gs: &mut Raster) {
        for &(id, value) in &self.registers {
            gs.reg(id, value);
        }
    }

    /// Draw it as the guest does.
    pub fn send(&self, gs: &mut Reference) {
        for &(id, value) in &self.registers {
            gs.reg(id, value);
        }
        for v in self.vertices() {
            let [s, t, q] = v.stq.map(u64::from);
            gs.reg(1, u64::from(v.rgba) | q << 32);
            gs.reg(2, s | t << 32);
            gs.reg(3, u64::from(v.uv[0]) | u64::from(v.uv[1]) << 16);
            gs.reg(10, u64::from(v.fog) << 56);
            let [x, y] = [v.x, v.y].map(|at| (at + 0x8000) as u64);
            gs.reg(5, x | y << 16 | u64::from(v.z) << 32);
        }
    }
}

/// Draws from the traced games that once had to stay on the CPU, and the
/// passes that they take.
const ALIAS_CASES: [(&str, usize); 9] = [
    (
        "masked strips tested against the depth in their own page",
        9,
    ),
    ("copied tiles that start above and left of the target", 1),
    ("strips into a depth-format target", 1),
    ("a depth-format copy", 1),
    ("a fan whose texture ends one page before the target", 1),
    ("a palette in the last blocks before the target", 1),
    ("columns whose last row reaches the target", 9),
    // Row Y samples from row 2 + 1.98 * Y on, so that bands start at rows
    // 0, 2, 5, 11, 23, 47, 95 and 190.
    ("an image halved in place", 8),
    ("a filtered fan at texel centers beside the target", 1),
];

fn alias_case(gs: &mut Reference, case: usize) {
    let sprite = |gs: &mut Reference, [x, y]: [i64; 2], [w, h]: [i64; 2], uv: [u64; 4], z: u64| {
        for (at, u, v) in [([x, y], uv[0], uv[1]), ([x + w, y + h], uv[2], uv[3])] {
            let [x, y] = at.map(|at| (16 * at + 0x8000) as u64);
            gs.reg(3, u | v << 16);
            gs.reg(5, x | y << 16 | z << 32);
        }
    };
    let triangle = |gs: &mut Reference, corners: [([f32; 3], [f32; 3], u64); 3]| {
        for ([x, y, z], stq, rgba) in corners {
            let [x, y] = [x, y].map(|at| (16.0 * at + 32768.0) as u64);
            let [s, t, q] = stq.map(|v| u64::from(v.to_bits()));
            gs.reg(1, rgba | q << 32);
            gs.reg(2, s | t << 32);
            gs.reg(5, x | y << 16 | (z as u64) << 32);
        }
    };
    for context in 0..2 {
        gs.reg(0x18 + context, 0x8000 | 0x8000 << 32);
    }
    let rgba = [
        0x8080_8080,
        0x4080_8080,
        0x7f_7f7f,
        0x8080_8080,
        0,
        0,
        0x8080_8080,
        0,
        0x8080_8080,
    ];
    gs.reg(1, rgba[case] | u64::from(1f32.to_bits()) << 32);
    // FRAME, ZBUF, TEST, ALPHA, TEX0, CLAMP, TEX1 and SCISSOR.
    let size = |w: u64, h: u64| (w - 1) << 16 | (h - 1) << 48;
    let tex = |base: u64, width: u64, format: u64, w: u64, h: u64, function: u64| {
        base | width << 14 | format << 20 | w << 26 | h << 30 | function << 34
    };
    let state = [
        [
            0xe0 | 8 << 16 | 0xff_ffff << 32,
            0xe0 | 1 << 24 | 1 << 32,
            0x7_0000,
            0x44,
            tex(0, 8, 27, 9, 9, 3) | 0x3e80 << 37,
            0,
            0,
            size(512, 448),
        ],
        [
            0x150 | 8 << 16,
            0x70 | 1 << 32,
            0x3_1003,
            0x44,
            tex(0xe00, 8, 0, 10, 10, 0),
            0x6fc_007f_c00a,
            0,
            size(512, 448),
        ],
        [
            0xdc | 10 << 16 | 0x31 << 24 | 0xff00_0000 << 32,
            0xdc | 1 << 24 | 1 << 32,
            0x3_0000,
            0x80_0000_00a8,
            tex(0xa00, 10, 0, 10, 10, 2),
            0,
            0,
            size(640, 448),
        ],
        [
            0x1e0 | 4 << 16 | 0x31 << 24,
            1 << 32,
            0x3_0000,
            0x48,
            tex(0x1e00, 8, 0x31, 9, 9, 1),
            5,
            0,
            size(256, 256),
        ],
        [
            0xa0 | 10 << 16,
            0x140 | 10 << 24 | 1 << 32,
            0x3_140b,
            0x80_0000_0068,
            tex(0, 10, 0, 10, 9, 0),
            0,
            0,
            size(640, 512),
        ],
        [
            8 << 16,
            0xf0 | 1 << 24,
            0x5_170b,
            0x44,
            tex(0x3ac0, 2, 20, 7, 7, 1) | 0x3ff6 << 37,
            0,
            0x20,
            size(512, 448),
        ],
        [
            0x70 | 8 << 16 | 0xff00_0000 << 32,
            0,
            0x2_0002,
            0x48,
            tex(0, 8, 0, 10, 9, 0),
            5,
            0x60,
            size(512, 512),
        ],
        [
            0xdc | 10 << 16 | 0xff00_0000 << 32,
            0xdc | 1 << 24 | 1 << 32,
            0x3_0000,
            0x7e_0000_0068,
            tex(0x1b80, 10, 0, 10, 10, 2),
            0,
            0x60,
            size(640, 448),
        ],
        // The texture fills pages 0 to 139. Texels -1, which repeats as 1023,
        // and 640 of its last rows are in the target.
        [
            0x8c | 10 << 16,
            1 << 32,
            0x3_0000,
            0x44,
            tex(0, 10, 0, 10, 9, 0),
            4,
            0x60,
            size(640, 448),
        ],
    ][case];
    let ids = [0x4c, 0x4e, 0x47, 0x42, 6, 8, 0x14, 0x40];
    let prim = [0x156, 0x156, 0x156, 0x316, 0x5d, 0x7c, 0x316, 0x116, 0x115][case];
    for (id, value) in ids.into_iter().zip(state) {
        gs.reg(id + (prim >> 9 & 1), value);
    }
    gs.reg(0x46, 1);
    gs.reg(0, prim as u64);
    match case {
        0 | 2 => {
            for i in 0..16 {
                let left = 512 * i + 8;
                let uv = [left, 8, left + 512, 448 * 16 + 8];
                sprite(gs, [32 * i as i64, 0], [32, 448], uv, 65448);
            }
        }
        1 => {
            for i in 0..8 {
                let uv = [1024 * i, 0, 1024 * (i + 1), 512];
                sprite(gs, [64 * i as i64 - 1, -1], [64, 32], uv, 65530);
            }
            // Another shader path takes copies that change the size.
            sprite(gs, [-1, 40], [64, 32], [0, 0, 512, 256], 65530);
        }
        3 => sprite(gs, [0, 0], [256, 256], [0, 0, 8192, 7167], 0),
        4 => {
            let (near, far) = (
                [0.000_542_534_7, 0.001_085_069_4],
                [0.694_986_9, 1.112_196_1],
            );
            let corner = |x: usize, y: usize| {
                let at = [[2.0, 642.0][x], [2.0, 514.0][y], 65535.0];
                let st = [[near[0], far[0]][x], [near[1], far[1]][y], 1.111_111];
                (at, st, 0x0f00_2537)
            };
            triangle(gs, [corner(0, 0), corner(1, 1), corner(1, 0)]);
        }
        5 => triangle(
            gs,
            [
                (
                    [77.0625, 20.875, 18761.0],
                    [8.452_546e-6, 4.707_312e-6, 8.796_146e-6],
                    0x8032_3734,
                ),
                (
                    [78.125, 5.5625, 18822.0],
                    [8.479_895e-6, 9.376_144e-6, 8.824_606e-6],
                    0x8032_3734,
                ),
                (
                    [57.875, 5.1875, 18883.0],
                    [6.2e-5, 9.4e-6, 8.85e-6],
                    0x8032_3734,
                ),
            ],
        ),
        6 => {
            for i in 0..8 {
                let left = 1024 * i + 8;
                let uv = [left, 8, left + 1024, 448 * 16 + 8];
                sprite(gs, [64 * i as i64, 0], [64, 512], uv, 0);
            }
        }
        7 => sprite(gs, [0, 0], [321, 225], [40, 40, 10248, 7176], 0),
        _ => {
            for (x, y) in [(0, 0), (0, 448), (640, 448), (640, 0)] {
                let [x, y] = [16 * x, 16 * y];
                gs.reg(3, (x + 8) | ((y + 8) << 16));
                gs.reg(5, (x + 0x8000) | ((y + 0x8000) << 16));
            }
        }
    }
}

/// Fill local memory with the same noise on each side.
fn fill_with_noise(pair: [&mut Reference; 2]) {
    for gs in pair {
        let ram = gs.raster.as_mut().unwrap().vram.as_mut_slice();
        for (i, v) in ram.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *v = (i as u32)
                .wrapping_mul(0x9e37_79b9)
                .rotate_left(9)
                .to_le_bytes();
        }
    }
}

/// The result of these depends on the order of their pixels, and bands of
/// rows from top to bottom do not have it.
#[test]
fn draws_that_need_guest_order_stay_on_the_cpu() {
    type State = [u64; 3];
    let frame = |width: u64| width << 16;
    let tex = |page: u64| (32 * page) | (2 << 14) | 7 << 26 | 7 << 30 | 3 << 34;
    let masked = 1 << 32;
    // FRAME, ZBUF and TEX0 of the draw, and of one with independent pixels.
    let cases: [(_, _, &[[u64; 2]], [State; 2]); 4] = [
        (
            "a sprite wider than its target",
            6,
            &[[0, 0], [100, 100]],
            [[frame(1), masked, 0], [frame(2), masked, 0]],
        ),
        (
            "a target that reaches around memory",
            6,
            &[[0, 0], [900, 300]],
            [[frame(63), masked, 0], [frame(15), masked, 0]],
        ),
        (
            // Pixel (X, Y) writes its depth where (X + 32, Y + 16) has its
            // color.
            "a line drawn upward with color and depth in one page",
            1,
            &[[63, 31], [0, 0]],
            [[frame(1), 0, 0], [frame(1), 1, 0]],
        ),
        (
            "an image moved by one pixel",
            0x113,
            &[[8, 8], [72, 8], [8, 72]],
            [[frame(2), masked, tex(0)], [frame(2), masked, tex(8)]],
        ),
    ];
    for (name, prim, corners, states) in cases {
        for ([frame, zbuf, tex], queued) in states.into_iter().zip([0, 1]) {
            let mut gs = Reference::new().unwrap();
            gs.enable_compute();
            gs.reg(0x40, 2047 << 16 | 2047 << 48);
            gs.reg(0x4c, frame);
            gs.reg(0x4e, zbuf);
            gs.reg(0x47, 0x3_0000);
            gs.reg(6, tex);
            gs.reg(0, prim);
            for &[x, y] in corners {
                // The texel left of and above the pixel.
                gs.reg(
                    3,
                    (16 * x).saturating_sub(8) | (16 * y).saturating_sub(8) << 16,
                );
                gs.reg(5, (16 * x) | ((16 * y) << 16));
            }
            let batch = &gs.raster.as_ref().unwrap().batch;
            assert_eq!(batch.records().len(), queued, "{name}");
        }
    }
}

#[test]
fn draws_that_alias_their_own_pages_stay_on_the_device() {
    for (case, (name, passes)) in ALIAS_CASES.into_iter().enumerate() {
        let backend = SoftGpu::new();
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        alias_case(&mut gpu, case);
        alias_case(&mut cpu, case);
        // A draw on the CPU would have resolved the ones before it.
        assert!(backend.lock().unwrap().batches.is_empty(), "{name}");
        assert_eq!(backend.lock().unwrap().copied_pages, 0, "{name}");
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{name}");
        let batches = &backend.lock().unwrap().batches;
        assert_eq!((batches.len(), batches[0].len()), (1, passes), "{name}");
    }
}

#[test]
fn devices_match_scalar_when_draws_alias_their_own_pages() {
    for (device, make) in devices() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(make()));
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        for (case, (name, _)) in ALIAS_CASES.into_iter().enumerate() {
            alias_case(&mut gpu, case);
            alias_case(&mut cpu, case);
            assert!(gpu.debug_vram() == cpu.debug_vram(), "{name} on {device}");
        }
        let mut next = random(0x3c6e_f372_fe94_f82b);
        let mut queued = 0;
        let mut targets = None;
        for i in 0..4000 {
            let draw = RandomDraw::new(&mut next, targets.filter(|_| i % 8 != 0));
            targets = Some(draw.targets);
            draw.send(&mut gpu);
            draw.send(&mut cpu);
            queued += usize::from(!gpu.raster.as_ref().unwrap().batch.records().is_empty());
            // Compare now and then, so that most draws follow pending ones.
            if i % 50 == 49 {
                let same = gpu.debug_vram() == cpu.debug_vram();
                assert!(same, "one of 50 draws before {i} on {device}");
            }
        }
        assert!(queued > 2000, "{queued}");
    }
}

/// Transfers of random shape, some interrupted by a draw or a checkpoint.
#[test]
fn device_uploads_match_scalar_across_random_transfers() {
    for (device, make) in devices() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(make()));
        let mut cpu = Reference::new().unwrap();
        for gs in [&mut gpu, &mut cpu] {
            let ram = gs.raster.as_mut().unwrap().vram.as_mut_slice();
            for (i, v) in ram.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *v = (i as u32).wrapping_mul(0x9e37_79b9).to_le_bytes();
            }
            gs.reg(0x40, 2047 << 16 | 2047 << 48);
        }
        assert!(gpu.checkpoint_vram());
        let mut next = random(0x6a09_e667_f3bc_c908);
        let mut queued = 0;
        for i in 0..600 {
            let format = TRANSFER_FORMATS[(next() % 14) as usize];
            let edge = |v: u64| {
                if v.is_multiple_of(8) {
                    2048 - v / 8 % 60
                } else {
                    v / 8 % 200
                }
            };
            let size = |v: u64| {
                1 + if v.is_multiple_of(2) {
                    (v / 2 % 9) * 8 + 7
                } else {
                    v / 2 % 180
                }
            };
            let dst = (next() % 16384) | ((next() % 9) << 16) | format << 24;
            let (x, y) = (edge(next()) & 2047, edge(next()) & 2047);
            let (w, h) = (size(next()), size(next()));
            for gs in [&mut gpu, &mut cpu] {
                gs.reg(0x50, dst << 32);
                gs.reg(0x51, (x | y << 16) << 32);
                gs.reg(0x52, w | h << 32);
                gs.reg(0x53, 0);
            }
            hold_memory_on_device(&mut gpu);
            let words = ((w * h) as usize * Surface::transfer(dst).bits()).div_ceil(64);
            // Some transfers never finish, some get too much data.
            let words = match next() % 8 {
                0 => words / 2,
                1 => words + 3,
                _ => words,
            };
            let cut = (next() as usize) % (2 * words + 2);
            let data: Vec<u8> = (0..words).flat_map(|_| next().to_le_bytes()).collect();
            let mut word = 0;
            while word < words {
                if word == cut {
                    let (page, color, corner) = (next() % 512, next() as u32, next() % 500);
                    let checkpoint = next().is_multiple_of(2);
                    for gs in [&mut gpu, &mut cpu] {
                        gs.reg(0x4c, page | 1 << 16);
                        gs.reg(0, 6 | 64);
                        gs.reg(1, u64::from(color));
                        gs.reg(5, corner | corner << 16);
                        gs.reg(5, 900 | 400 << 16);
                        if checkpoint {
                            gs.checkpoint();
                        }
                    }
                }
                // The device side takes them in one piece on each side of the cut.
                let end = if word < cut { cut.min(words) } else { words };
                gpu.settled().image(data[8 * word..8 * end].as_chunks().0);
                for v in data[8 * word..8 * end].as_chunks().0 {
                    cpu.upload(u64::from_le_bytes(*v));
                }
                queued += usize::from(word == 0 && gpu.raster.as_ref().unwrap().batch.gpu_transfer);
                word = end;
            }
            // Compare now and then, so that most transfers overlap pending ones.
            if i % 40 == 39 {
                assert!(
                    gpu.debug_vram() == cpu.debug_vram(),
                    "transfer {i} on {device}: {dst:#x} at {x},{y} size {w}x{h}"
                );
            }
        }
        assert!(queued > 400, "{queued}");
    }
}

#[test]
fn ordered_depth_gouraud_and_alpha_fail_match_serial_vram() {
    for format in [0u64, 1] {
        let mut fast = Reference::new().unwrap();
        fast.enable_compute();
        let mut slow = Reference::new().unwrap();
        for gs in [&mut fast, &mut slow] {
            gs.reg(0x40, 63 << 16 | 63 << 48);
            gs.reg(0x4c, 1 << 16);
            gs.reg(0x4e, 4 | format << 24);
            for i in 0..16u64 {
                let z = (i ^ 3) << 32;
                gs.reg(0x47, 0x10000 | ((i & 3) << 17) | ((i >> 2) << 12) | 1);
                gs.reg(0, 6);
                gs.reg(1, 0x808000ff);
                gs.reg(5, z);
                gs.reg(5, z | 1024 | 1024 << 16);
            }
            gs.reg(0x47, 0x50000);
            gs.reg(0, 11);
            for (xy, c) in [
                (0, 0x80112233),
                (1024, 0x7faa22bb),
                (1024 << 16, 0x90887766),
            ] {
                gs.reg(1, c);
                gs.reg(5, xy | 20 << 32);
            }
        }
        let mut submission = Submission::default();
        submission.stage(&mut fast, true, |_, _| {});
        assert_eq!(submission.grid(), [4, 4]);
        fast.checkpoint();
        assert!(fast.debug_vram() == slow.debug_vram());
    }
}

fn gradient_scene(gs: &mut Reference, frame: u64, depth: u64, format: u64, window: bool) {
    gs.display[0] = 1;
    gs.display[7] = 1 << 9 | frame << 15;
    gs.display[8] = 63 << 32 | 63 << 44;
    gs.reg(0x40, 3 | 63 << 16 | 5 << 32 | 63 << 48);
    gs.reg(0x4c, 1 << 16 | frame << 24 | 0x00200100 << 32);
    gs.reg(0x4e, 4 | depth << 24);
    gs.reg(0x47, 0x30000);
    gs.reg(0x45, 1);
    gs.reg(0x44, 0x2143756121437654);
    gs.reg(0x46, u64::from(window));
    gs.reg(0x42, 0x44);
    // Both sides of Q=1 use the bilinear filter.
    gs.reg(0x14, 32 | 1 << 6);
    gs.reg(0x3b, 0xe0_00008032);
    gs.reg(0x3d, 0x123456);
    let tex = 258
        | 2 << 14
        | format << 20
        | 7 << 26
        | 6 << 30
        | 1 << 34
        | 800 << 37
        | (u64::from(window) * ((1 << 55) | (2 << 51)));
    gs.reg(6, tex);
    gs.reg(0x1c, 8 | 2 << 6 | 7 << 12);
    gs.reg(8, 12 | 63 << 24 | 1 << 34);
    for (base, width) in [(258u64, 2u64), (800, 8)] {
        gs.reg(0x50, (base | width << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, (width * 64) | 32 << 32);
        gs.reg(0x53, 0);
        for i in 0..width * 1024 {
            gs.upload(i.wrapping_mul(0x9e3779b987654321));
        }
    }
    for pass in 0..3u64 {
        if pass != 0 {
            // Change live texture data after its previous users have queued.
            gs.reg(0x50, (258 | 2 << 16) << 32);
            gs.reg(0x52, 128 | 16 << 32);
            gs.reg(0x53, 0);
            for i in 0..1024u64 {
                gs.upload((pass + i).wrapping_mul(0x82736455ab12cd34));
            }
        }
        gs.reg(0, 3 | 8 | 16 | 32 | 64 | if pass == 1 { 256 } else { 0 });
        let mut vertices = [
            (1u64, 2u64, 0x80112233u64, 0xff001201u64, 0.25f32),
            (1001, 151, 0x7ffaaabb, 0x30708090, 1.0),
            (129, 991, 0x90fe7788, 0x41, 1.75),
        ];
        if pass == 1 {
            vertices.swap(1, 2);
        }
        for (x, y, c, z, q) in vertices {
            gs.reg(1, c | u64::from(q.to_bits()) << 32);
            gs.reg(
                2,
                u64::from(((x as f32 - 40.) / 1536.).to_bits())
                    | u64::from((y as f32 / 1024.).to_bits()) << 32,
            );
            gs.reg(3, x | y << 16);
            gs.reg(10, (x & 255) << 56);
            gs.reg(5, (x + pass * 4) | y << 16 | z << 32);
        }
    }
}

#[test]
fn indexed_gradients_keep_texture_versions_and_both_halves_of_each_word() {
    for (frame, depth, format, window) in [
        (0, 2, 19, false),
        (1, 0, 27, true),
        (2, 10, 20, true),
        (10, 1, 2, false),
    ] {
        let mut gpu = Reference::new().unwrap();
        gpu.enable_compute();
        let mut scalar = Reference::new().unwrap();
        for gs in [&mut gpu, &mut scalar] {
            gradient_scene(gs, frame, depth, format, window);
        }
        let mut submission = Submission::default();
        let mut maps = Vec::new();
        submission.stage(&mut gpu, true, |offset, bytes| {
            assert!(offset + bytes.len() <= GS_BUFFER_SIZE);
            if bytes.len() == super::batch::RECORD_BYTES {
                maps.push(u32::from_le_bytes(bytes[41 * 4..].try_into().unwrap()));
            }
        });
        // 16-bit color or depth words pair the pixels at X and X + 8.
        let paired = u32::from(matches!(frame, 2 | 10) || matches!(depth, 2 | 10));
        assert_eq!(
            submission.passes(),
            [[0, 3, 5 << 16, 4 | paired << 14 | 4 << 16]]
        );
        maps.sort_unstable();
        assert_eq!(maps.len(), 3);
        assert_eq!(maps[0], 0);
        assert!(maps[1] > 0 && maps[1] != maps[2]);
        assert!(gpu.debug_vram() == scalar.debug_vram());
    }
}

#[test]
fn disjoint_blit_preserves_draws_but_reading_a_target_resolves_them() {
    let mut gpu = Reference::new().unwrap();
    gpu.enable_compute();
    let mut scalar = Reference::new().unwrap();
    for gs in [&mut gpu, &mut scalar] {
        gs.reg(0x4c, 1 << 16);
        gs.reg(0, 6);
        gs.reg(1, 0x98765432);
        gs.reg(5, 0);
        gs.reg(5, 512 | 512 << 16);
        gs.reg(0x50, 64 | 1 << 16 | 96 << 32 | 1 << 48);
        gs.reg(0x52, 16 | 16 << 32);
        gs.reg(0x53, 2);
    }
    let mut submission = Submission::default();
    submission.stage(&mut gpu, true, |_, _| {});
    assert_eq!(submission.passes()[0][1], 1);
    for gs in [&mut gpu, &mut scalar] {
        gs.reg(0x50, 1 << 16 | 96 << 32 | 1 << 48);
        gs.reg(0x53, 2);
    }
    submission.stage(&mut gpu, true, |_, _| {});
    assert!(submission.passes().is_empty());
    assert!(gpu.debug_vram() == scalar.debug_vram());
}

#[test]
fn pass_restarts_preserve_incremental_submission_and_dependency_order() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    let draw = |gs: &mut Reference, base: u64| {
        gs.reg(0x4c, base | 1 << 16);
        gs.reg(0, 6);
        gs.reg(1, 0x87654321);
        gs.reg(5, 0);
        gs.reg(5, 256 | 256 << 16);
    };
    let mut s = Submission::default();
    draw(&mut gs, 0);
    s.stage(&mut gs, true, |_, _| {});
    s.commit();
    draw(&mut gs, 0);
    draw(&mut gs, 1);
    draw(&mut gs, 0);
    for _ in 0..2 {
        s.stage(&mut gs, false, |_, _| {});
        assert_eq!(s.passes(), [0, 1, 2].map(|i| [i, 1, 0, 0x10001]));
    }
    s.commit();
    s.stage(&mut gs, false, |_, _| {});
    assert!(s.passes().is_empty());
    s.stage(&mut gs, true, |_, _| {});
    let counts: Vec<_> = s.passes().iter().map(|pass| pass[1]).collect();
    assert_eq!(counts, [2, 1, 1]);
}

#[test]
fn texture_filter_matches_scalar_across_axis_modes_and_fractional_offsets() {
    // Each tile uses a different pair of wrap modes. Moving by 17
    // sixteenths per pixel visits every fraction and crosses both
    // edges of the eight-texel source. Region repeat folds adjacent
    // coordinates together even away from the texture boundaries.
    fn scene(gs: &mut Reference, linear: bool) {
        gs.reg(0x4c, 1 << 16);
        gs.reg(0x4e, 1 << 32);
        gs.reg(0x40, 63 << 16 | 63 << 48);
        gs.reg(0x14, if linear { 32 | 1 << 6 } else { 0 });
        gs.reg(6, 256 | 1 << 14 | 3 << 26 | 3 << 30 | 3 << 34);
        gs.reg(0, 6 | 16 | 256);
        for v in 0..4 {
            for u in 0..4 {
                gs.reg(8, u | v << 2 | 2 << 4 | 5 << 14 | 2 << 24 | 5 << 34);
                for i in [0, 16] {
                    let uv = 17 * i;
                    gs.reg(3, uv | uv << 16);
                    gs.reg(5, (16 * u + i) << 4 | (16 * v + i) << 20);
                }
            }
        }
    }
    for (name, backend, mut field) in backends() {
        let mut gpu = Reference::new().unwrap();
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        gpu.attach_backend(backend);
        for linear in [false, true] {
            scene(&mut cpu, linear);
            scene(&mut gpu, linear);
            assert_eq!(gpu.raster.as_ref().unwrap().batch.records().len(), 16);
            field(&mut gpu);
            assert!(
                gpu.debug_vram() == cpu.debug_vram(),
                "{name}, linear={linear}"
            );
        }
    }
}

#[test]
fn shared_shading_preserves_line_hits_and_optional_components() {
    fn grid(gs: &mut Reference) {
        gs.reg(0x4c, 2 << 16);
        gs.reg(0x4e, 1 << 32);
        gs.reg(0x40, 127 << 16 | 127 << 48);
        gs.reg(0x3d, 0x3868ca);
        gs.reg(0x42, 0x44);
        gs.reg(6, 512 | 1 << 14 | 3 << 26 | 3 << 30 | 1 << 34);
        // Each row ends after RGBA, UV or STQ, with optional fog.
        for row in 0..12u64 {
            let texture = [0, 16 | 256, 16][row as usize % 3];
            let flags = texture | (((row / 3) & 1) * 8) | ((row / 6) * 32) | 64;
            for (col, (kind, positions)) in [
                (0, &[(16, 16)][..]),
                // Two hits in one pixel must blend twice, in order.
                (1, &[(0, 0), (17, 10)][..]),
                (2, &[(96, 80), (3, 8)][..]),
                (1 | 128, &[(19, 25), (91, 73)][..]),
                (3, &[(11, 10), (96, 12), (25, 97)][..]),
                (3 | 128, &[(13, 9), (89, 16), (25, 91)][..]),
                (6, &[(0, 0), (80, 96)][..]),
            ]
            .into_iter()
            .enumerate()
            {
                gs.reg(0, kind | flags);
                for (i, &(x, y)) in positions.iter().enumerate() {
                    let q = [1.0f32, 0.75, 1.5][i];
                    gs.reg(
                        1,
                        [0x404080ff, 0x70ffa040, 0x55c02314][i] | u64::from(q.to_bits()) << 32,
                    );
                    gs.reg(
                        2,
                        u64::from((x as f32 / 128.).to_bits())
                            | u64::from((y as f32 / 128.).to_bits()) << 32,
                    );
                    gs.reg(3, x | y << 16);
                    gs.reg(10, [11, 207, 89][i] << 56);
                    gs.reg(5, (col as u64 * 256 + x) | (row * 160 + y) << 16);
                }
            }
        }
    }
    for (name, backend, mut field) in backends() {
        let mut gpu = Reference::new().unwrap();
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        gpu.attach_backend(backend);
        grid(&mut cpu);
        grid(&mut gpu);
        assert_eq!(gpu.raster.as_ref().unwrap().batch.records().len(), 84);
        field(&mut gpu);
        let actual = gpu.debug_vram();
        let expected = cpu.debug_vram();
        assert!(
            actual == expected,
            "{name}, first byte {:?}",
            actual.iter().zip(expected).position(|(a, b)| a != b)
        );
    }
}

#[test]
fn devices_match_scalar_vram_and_scanout_byte_for_byte() {
    for (name, make) in devices() {
        let device = make();
        let mut gpu = Reference::new().unwrap();
        gpu.enable_compute();
        let mut scalar = Reference::new().unwrap();
        for (frame, depth, format, window) in [
            (0, 2, 19, false),
            (1, 0, 27, true),
            (2, 10, 20, true),
            (10, 1, 2, false),
        ] {
            for gs in [&mut gpu, &mut scalar] {
                gs.reset();
                gradient_scene(gs, frame, depth, format, window);
            }
            let mut device = device.lock().unwrap();
            assert!(device.stage(&mut gpu));
            let shown = present(&mut *device, &gpu);
            let scene = format!("{frame} {depth} {format} {window} on {name}");
            assert!(device.memory() == scalar.debug_vram(), "{scene}");
            let mut expected = vec![0; shown.len()];
            scalar.scanout(&mut expected, false);
            assert!(shown == expected, "scanout of {scene}");
        }

        // Wide 18-bit coordinates, a perspective sprite, a line strip and a
        // transfer. The checkpoint below follows an asynchronous retire, so
        // it must still find every page the queued batch writes.
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        for gs in [&mut gpu, &mut scalar] {
            gs.reset();
            gs.display[0] = 1;
            gs.display[7] = 70 | (10 << 9);
            gs.display[8] = 639 << 32 | 223 << 44;
            gs.reg(0x50, (10 << 16) << 32);
            gs.reg(0x51, 0);
            gs.reg(0x52, 128 | 64 << 32);
            gs.reg(0x53, 0);
            for i in 0..4096u64 {
                gs.upload(i.wrapping_mul(0x9e3779b97f4a7c15) | 0x80000000_80000000);
            }
            gs.reg(0x4c, 70 | 10 << 16);
            gs.reg(0x4e, 210);
            gs.reg(0x47, 0x30000);
            gs.reg(0x40, 639 << 16 | 223 << 48);
            gs.reg(0x42, 0x44);
            gs.reg(0x14, 32);
            gs.reg(6, 10 << 14 | 10 << 26 | 9 << 30 | 1 << 34);
            gs.reg(8, 5);
            gs.reg(0x18, 45000 | 45000 << 32);
            gs.reg(0, 3 | 8 | 16);
            for (rx, ry, z, c, u, v) in [
                (0u64, 44900u64, 100u64, 0x80ff2040u64, 32u64, 32u64),
                (65535, 45200, 500, 0x8020ff80, 1024, 256),
                (45500, 65535, 300, 0x804080ff, 512, 800),
            ] {
                gs.reg(1, c | u64::from(1.0f32.to_bits()) << 32);
                gs.reg(3, u | v << 16);
                gs.reg(5, rx | ry << 16 | z << 32);
            }
            gs.reg(0x18, 0);
            gs.reg(0, 6 | 16 | 64);
            gs.reg(1, 0x80808080 | u64::from(f32::NAN.to_bits()) << 32);
            gs.reg(
                2,
                u64::from(0.01f32.to_bits()) | u64::from(0.01f32.to_bits()) << 32,
            );
            gs.reg(5, (16 * 16) | (16 * 16) << 16 | 600 << 32);
            gs.reg(1, 0x60c0a090 | u64::from(2.0f32.to_bits()) << 32);
            gs.reg(
                2,
                u64::from(0.18f32.to_bits()) | u64::from(0.16f32.to_bits()) << 32,
            );
            gs.reg(5, (140 * 16) | (110 * 16) << 16 | 600 << 32);
            gs.reg(0, 2 | 8 | 16 | 64 | 256);
            for (px, py, z, c, u, v) in [
                (
                    10u64 * 16 + 3,
                    12u64 * 16 + 7,
                    700u64,
                    0x80ff00ffu64,
                    16u64,
                    16u64,
                ),
                (220 * 16 + 11, 95 * 16 + 2, 750, 0x5000ffff, 800, 400),
                (45 * 16 + 5, 180 * 16 + 13, 800, 0x70ffff00, 300, 700),
                (45 * 16 + 5, 180 * 16 + 13, 810, 0x80ffffff, 320, 720),
            ] {
                gs.reg(1, c);
                gs.reg(3, u | v << 16);
                gs.reg(5, px | py << 16 | z << 32);
            }
            gs.reg(0x50, (2240 | 10 << 16) << 32);
            gs.reg(0x51, (8 << 32) | (8 << 48));
            gs.reg(0x52, 32 | 16 << 32);
            gs.reg(0x53, 0);
            for i in 0..256u64 {
                gs.upload(0xff112233_ff445566 ^ i.wrapping_mul(0x0102030405060708));
            }
            gs.reg(0, 6 | 64);
            gs.reg(1, 0x40804020);
            gs.reg(5, 0);
            gs.reg(5, (64 * 16) | (48 * 16) << 16 | 900 << 32);
        }
        let shown = {
            let mut device = device.lock().unwrap();
            assert!(device.stage(&mut gpu));
            present(&mut *device, &gpu)
        };
        assert!(gpu.checkpoint_vram());
        assert!(gpu.debug_vram() == scalar.debug_vram(), "{name}");
        let mut expected = vec![0; shown.len()];
        scalar.scanout(&mut expected, false);
        assert!(shown == expected, "{name}");
    }
}

/// Start the scanout of a staged field as the core does without a filter.
fn start_picture(device: &mut dyn device::Device, gs: &Reference, bob: bool) {
    let (w, h) = gs.size();
    let (w, h) = (w as u32, h as u32);
    let field = if gs.display[2] & 3 == 3 {
        4
    } else if bob && gs.display[2] & 1 != 0 {
        1 | (gs.csr >> 12) as u32 & 2
    } else {
        0
    };
    let display = [0, gs.display[0] as u32, field, w << 8 | h << 20];
    assert!(device.present([w, h], display));
}

fn present(device: &mut dyn device::Device, gs: &Reference) -> Vec<u32> {
    start_picture(device, gs, false);
    device.picture()
}

/// A movie only uploads its pictures, so no draw makes the device run. The
/// registers change with each picture too.
#[test]
fn devices_show_uploads_and_every_mix_of_display_circuits() {
    for (name, make) in devices() {
        let device = make();
        let mut gs = Reference::new().unwrap();
        gs.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        let mut next = random(0x243f_6a88_85a3_08d3);
        for case in 0..240u64 {
            // Two frames of 128 pixels. The second one wraps to page 0.
            for (i, base) in [(0, next() % 500), (1, 510)] {
                let format = [0, 1, 2, 10][next() as usize % 4];
                gs.reg(0x50, ((base * 32) | (2 << 16) | format << 24) << 32);
                gs.reg(0x51, 0);
                gs.reg(0x52, 128 | 64 << 32);
                gs.reg(0x53, 0);
                for _ in 0..if format & 2 == 0 { 4096 } else { 2048 } {
                    gs.upload(next());
                }
                let at = (next() % 40) << 32 | (next() % 20) << 43;
                gs.display[7 + 2 * i] = base | 2 << 9 | format << 15 | at;
            }
            gs.display[0] = next() & 0xffe3 | (next() % 4);
            gs.display[2] = next() & 3;
            gs.display[14] = next() & 0xff_ffff;
            gs.csr = next() & 1 << 13;
            let size = (next() % 80) << 32 | (next() % 40) << 44;
            gs.display[8] = size;
            gs.display[10] = size;
            if case >= 200 {
                // Each 16-bit word supplies pixels eight columns apart.
                // Test both halves and incomplete blocks at the right edge.
                let i = (case - 200) as usize;
                let w = [1u64, 7, 8, 9, 15, 16, 17, 31, 32, 33, 65][i % 11];
                gs.display[8] = (w - 1) << 32 | 18 << 44;
                gs.display[10] = gs.display[8];
                gs.display[0] = [1, 2, 3, 0x8067, 0x80a3, 0xa3, 0xff23, 0x23][i % 8];
                for id in [7, 9] {
                    let fmt = [2, 10][(i / 8 + id / 2) % 2];
                    gs.display[id] = (gs.display[id] & 0x7fff) | fmt << 15 | 16 << 32 | 1 << 43;
                }
            }
            let bob = next() & 1 != 0;
            let shown = {
                let mut device = device.lock().unwrap();
                assert!(device.stage(&mut gs));
                start_picture(&mut *device, &gs, bob);
                device.picture()
            };
            let mut expected = vec![0; shown.len()];
            gs.scanout(&mut expected, bob);
            assert!(
                shown == expected,
                "case {case} on {name}: {:x?}",
                gs.display
            );
        }
    }
}

/// Blend layers over the frame of two fields ago and show the last one. The
/// host replaces a texture that no draw has changed, and the device a stripe
/// of the target. Every other field takes the texture from the high bytes of
/// its page, with a palette from the same data.
fn layered_field(gs: &mut Reference, field: u64, layers: u64) {
    let [target, shown] = [field % 2 * 224, (field + 1) % 2 * 224];
    gs.display[0] = 1;
    gs.display[7] = shown | 16 << 9;
    gs.display[8] = 1023 << 32 | 447 << 44;
    gs.reg(0x40, 1023 << 16 | 447 << 48);
    gs.reg(0x4c, target | 16 << 16);
    gs.reg(0x4e, 1 << 32);
    gs.reg(0x47, 0x30000);
    gs.reg(0x42, 0x44);
    for (base, words) in [(480 * 32, 2048), (target * 32, 256)] {
        gs.reg(0x50, (base | 1 << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, 64 | (words / 32) << 32);
        gs.reg(0x53, 0);
        for i in 0..words {
            gs.upload((field << 32 | i).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        }
    }
    let high = field % 2 * (27 << 20 | (480 * 32 + 16) << 37 | 1 << 61);
    gs.reg(
        6,
        (480 * 32) | (1 << 14) | 6 << 26 | 6 << 30 | 1 << 34 | high,
    );
    gs.reg(0x14, 32);
    gs.reg(0, 6 | 16 | 64 | 256);
    for layer in 0..layers {
        gs.reg(1, 0x4080_8080 + layer * 0x01_0203);
        gs.reg(3, layer * 7);
        gs.reg(5, 0);
        gs.reg(3, (layer * 7 + 1000) | 900 << 16);
        gs.reg(5, (1024 * 16) | ((448 * 16) << 16));
    }
}

/// The host prepares fields while the device still draws earlier ones.
#[test]
fn fields_in_flight_match_fields_that_run_alone() {
    const FIELDS: u64 = 8;
    let mut scalar = Reference::new().unwrap();
    let mut expected = Vec::new();
    for field in 0..FIELDS {
        layered_field(&mut scalar, field, 1);
        let mut picture = vec![0; 1024 * 448];
        scalar.scanout(&mut picture, false);
        expected.push(picture);
    }
    for (name, make) in devices() {
        let device = make();
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        let mut run = |layers: u64, alone: bool| {
            gpu.reset();
            let mut pictures = Vec::new();
            for field in 0..FIELDS {
                layered_field(&mut gpu, field, layers);
                assert!(device.lock().unwrap().stage(&mut gpu));
                if alone {
                    device.lock().unwrap().memory();
                }
                // Two fields are still on the device at the stage above.
                if field >= 2 {
                    pictures.push(device.lock().unwrap().picture());
                }
                // The core stops here in each field. Otherwise the machine
                // keeps its commands for a device that it may lose.
                if field % 3 != 0 {
                    assert!(gpu.frontend_boundary());
                }
                start_picture(&mut *device.lock().unwrap(), &gpu, false);
            }
            let mut device = device.lock().unwrap();
            pictures.extend([device.picture(), device.picture()]);
            (pictures, device.memory().to_vec())
        };
        let (pictures, memory) = run(1, false);
        assert!(pictures == expected, "{name}");
        assert!(memory == scalar.debug_vram(), "{name}");
        // Enough layers to keep the device behind the host.
        assert!(run(200, false) == run(200, true), "{name}");
    }
}

/// Whenever a frontend has control it may replace a device without notice.
/// The machine must be able to go on from what it has itself.
#[test]
fn a_device_that_may_vanish_never_has_the_only_copy() {
    for (name, make) in devices() {
        let device = make();
        if device.lock().unwrap().residency() != GsResidency::BeforeFrontend {
            continue;
        }
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        let mut scalar = Reference::new().unwrap();
        for step in 0..8 {
            for gs in [&mut gpu, &mut scalar] {
                layered_field(gs, step, 2);
            }
            match step % 4 {
                0 => gpu.raster.as_mut().unwrap().flush_batch(),
                1 => assert!(device.lock().unwrap().stage(&mut gpu)),
                2 => assert!(gpu.frontend_boundary()),
                _ => (),
            }
            let r = gpu.raster.as_mut().unwrap();
            let backend = r.backend.take();
            r.checkpoint_software();
            assert!(r.vram.as_slice() == scalar.debug_vram(), "{step} on {name}");
            r.backend = backend;
        }
    }
}

/// A line-for-line mirror of the interpolation shader's exact fast paths,
/// with `None` where the shader falls back to the 53-bit path.
mod fast_interpolation {
    pub struct Weights {
        pub eb: u64,
        pub ec: u64,
        pub den: u64,
        f: [f32; 3],
    }
    fn wide_float(v: u64) -> f32 {
        (v >> 32) as u32 as f32 * 4294967296.0 + v as u32 as f32
    }
    fn signed_float(v: u64) -> f32 {
        (v >> 32) as u32 as i32 as f32 * 4294967296.0 + v as u32 as f32
    }
    fn bits(v: u64) -> i32 {
        64 - v.leading_zeros() as i32
    }
    impl Weights {
        pub fn new(eb: u64, ec: u64, den: u64) -> Self {
            Self::with_scale(eb, ec, den, 1.0 / wide_float(den))
        }
        /// Vulkan lets a division be off by 2.5 units in the last place.
        pub fn with_scale(eb: u64, ec: u64, den: u64, scale: f32) -> Self {
            let f = [wide_float(eb) * scale, wide_float(ec) * scale, scale];
            Self { eb, ec, den, f }
        }
        fn digit16(&self, b: i32, c: i32, carry: &mut u32) -> i32 {
            let den = self.den as i32;
            let share = *carry as f32 * self.f[2] * 65536.0;
            let guess = share + self.f[0] * b as f32 + self.f[1] * c as f32;
            let mut q = guess.floor() as i32;
            let mut r = (*carry << 16)
                .wrapping_add((self.eb as u32).wrapping_mul(b as u32))
                .wrapping_add((self.ec as u32).wrapping_mul(c as u32))
                .wrapping_sub((den as u32).wrapping_mul(q as u32)) as i32;
            if r < 0 {
                r += den;
                q -= 1;
            } else if r >= den {
                r -= den;
                q += 1;
            }
            *carry = r as u32;
            q
        }
        fn weighted(e: u64, a: u32, b: u32) -> u64 {
            let t = e.wrapping_mul(u64::from(a.abs_diff(b)));
            if b >= a { t } else { t.wrapping_neg() }
        }
        pub fn floor_of(&self, a: u32, b: u32, c: u32, lo: u32, hi: u32) -> Option<(u32, u64)> {
            if self.den < 1 << 30 {
                let (mut k, mut carry) = (a, 0);
                let high = |v: u32| (v >> 16) as i32 - (a >> 16) as i32;
                if hi > 65535 {
                    let q = self.digit16(high(b), high(c), &mut carry);
                    k = k.wrapping_add((q as u32) << 16);
                }
                let low = |v: u32| (v & 65535) as i32 - (a & 65535) as i32;
                let q = self.digit16(low(b), low(c), &mut carry);
                return Some((k.wrapping_add(q as u32), carry.into()));
            }
            let x = self
                .den
                .wrapping_mul(u64::from(a))
                .wrapping_add(Self::weighted(self.eb, a, b))
                .wrapping_add(Self::weighted(self.ec, a, c));
            let fa = a as f32;
            let guess = fa + self.f[0] * (b as f32 - fa) + self.f[1] * (c as f32 - fa);
            let mut k = (guess.clamp(0.0, 4294967040.0) as u32).clamp(lo, hi);
            let mut r = x.wrapping_sub(self.den.wrapping_mul(u64::from(k)));
            let step = (signed_float(r) * self.f[2])
                .floor()
                .clamp(-1048576.0, 1048576.0) as i32;
            let moved = self.den.wrapping_mul(u64::from(step.unsigned_abs()));
            r = if step < 0 {
                r.wrapping_add(moved)
            } else {
                r.wrapping_sub(moved)
            };
            k = k.wrapping_add(step as u32);
            if (r as i64) < 0 {
                r = r.wrapping_add(self.den);
                k = k.wrapping_sub(1);
            } else if r >= self.den {
                r -= self.den;
                k = k.wrapping_add(1);
            }
            let exact = bits(u64::from(hi - lo)) + bits(self.den) <= 63
                && (r as i64) >= 0
                && r < self.den
                && (lo..=hi).contains(&k);
            exact.then_some((k, r))
        }
        pub fn integer(&self, a: u32, b: u32, c: u32) -> Option<u32> {
            let flat_b = a == b || self.eb == 0;
            let flat_c = a == c || self.ec == 0;
            if flat_b && flat_c {
                return Some(a);
            }
            let (lo, hi) = (a.min(b).min(c), a.max(b).max(c));
            let (k, r) = self.floor_of(a, b, c, lo, hi)?;
            let margin = (self.den >> (50 - bits(u64::from(hi)))) + 1;
            (r >= margin && self.den - r >= margin).then_some(k)
        }
        pub fn single(&self, a: u32, b: u32, c: u32) -> Option<u32> {
            let e = [a, b, c].map(|v| (v >> 23) & 255);
            let (low_e, high_e) = (e[0].min(e[1]).min(e[2]), e[0].max(e[1]).max(e[2]));
            if low_e == 0 || high_e == 255 || high_e - low_e > 7 || ((a ^ b) | (a ^ c)) >> 31 != 0 {
                return None;
            }
            let m: [u32; 3] = core::array::from_fn(|i| {
                (([a, b, c][i] & 0x7f_ffff) | 0x80_0000) << (e[i] - low_e)
            });
            let flat_b = m[0] == m[1] || self.eb == 0;
            let flat_c = m[0] == m[2] || self.ec == 0;
            if flat_b && flat_c {
                return Some(a);
            }
            let (lo, hi) = (m[0].min(m[1]).min(m[2]), m[0].max(m[1]).max(m[2]));
            let (k, r) = self.floor_of(m[0], m[1], m[2], lo, hi)?;
            let margin = (self.den >> (49 - bits(u64::from(hi)))) + 1;
            let p = 31 - k.leading_zeros() - 23;
            let up = if p == 0 {
                let twice = r << 1;
                let up = twice >= self.den;
                let gap = if up {
                    twice - self.den
                } else {
                    self.den - twice
                };
                if gap < margin << 1 {
                    return None;
                }
                up
            } else {
                let (low, mid) = (k & ((1 << p) - 1), 1 << (p - 1));
                if low == mid && r < margin || low == mid - 1 && self.den - r < margin {
                    return None;
                }
                low >= mid
            };
            let (mut mant, mut exponent) = ((k >> p) + u32::from(up), low_e + p);
            if mant == 1 << 24 {
                mant = 1 << 23;
                exponent += 1;
            }
            (exponent < 255).then_some((a & 0x8000_0000) | exponent << 23 | (mant & 0x7f_ffff))
        }
    }
    /// The software rasterizer's f64 evaluation.
    pub fn reference(w: &Weights, a: f64, b: f64, c: f64) -> f64 {
        let wb = w.eb as f64 / w.den as f64;
        let wc = w.ec as f64 / w.den as f64;
        a + wb * (b - a) + wc * (c - a)
    }
}

#[test]
fn fast_interpolation_mirror_matches_f64_reference() {
    use fast_interpolation::{Weights, reference};
    let mut seed = 0x1319_8a2e_0370_7344u64;
    let mut next = move || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let cases = if cfg!(debug_assertions) {
        300_000
    } else {
        3_000_000
    };
    let (mut fast_int, mut fast_single) = (0u32, 0u32);
    for i in 0..cases {
        // Barycentric numerators inside the triangle: eb + ec <= den < 2^35.
        let den = match next() % 3 {
            0 => 1 + next() % 4096,
            1 => 1 + next() % (1 << 24),
            _ => 1 + next() % (1 << 35),
        };
        let (eb, ec) = if next() % 4 == 0 {
            // Exact multiples hit integer and binary32 boundaries.
            let parts = 1 + next() % 16;
            let eb = next() % (parts + 1);
            (den / parts * eb, den / parts * (next() % (parts - eb + 1)))
        } else {
            let eb = next() % (den + 1);
            (eb, next() % (den - eb + 1))
        };
        let w = Weights::new(eb, ec, den);
        let value = |bits: u64| -> u32 {
            match i % 4 {
                0 => (bits & 255) as u32,
                1 => (bits & 0xffff) as u32,
                2 => bits as u32,
                _ => ((bits & 15) << (bits >> 60)) as u32,
            }
        };
        let base = next();
        let (a, b, c) = if next() % 3 == 0 {
            let near = |d: u64| (value(base) as u64 + d % 8) as u32;
            (near(next()), near(next()), near(next()))
        } else {
            (value(next()), value(next()), value(next()))
        };
        if let Some(got) = w.integer(a, b, c) {
            fast_int += 1;
            let want = reference(&w, a.into(), b.into(), c.into()) as u32;
            assert_eq!(got, want, "integer {a} {b} {c} eb={eb} ec={ec} den={den}");
        }
        let span = [1, 2, 4, 9][(next() % 4) as usize];
        let exp = 100 + next() % 50;
        let negative = next() % 4 == 0;
        let short = next() % 2 == 0;
        let single = |bits: u64| -> u32 {
            let mantissa = (bits >> 8) & if short { 0x78_0000 } else { 0x7f_ffff };
            (u64::from(negative) << 31 | (exp - bits % span) << 23 | mantissa) as u32
        };
        let (a, b, c) = (single(next()), single(next()), single(next()));
        if let Some(got) = w.single(a, b, c) {
            fast_single += 1;
            let [fa, fb, fc] = [a, b, c].map(|v| f64::from(f32::from_bits(v)));
            let want = (reference(&w, fa, fb, fc) as f32).to_bits();
            assert_eq!(
                got, want,
                "single {a:#x} {b:#x} {c:#x} eb={eb} ec={ec} den={den}"
            );
        }
    }
    // Most values must take the fast paths for them to matter.
    assert!(
        fast_int > cases * 3 / 5 && fast_single > cases / 2,
        "{fast_int} {fast_single}"
    );
}

/// The quotient and the remainder are exact for every denominator, also with
/// the largest error that a device may make in the reciprocal.
#[test]
fn interpolated_quotients_are_exact_despite_float_error() {
    use fast_interpolation::Weights;
    let mut next = random(0x6a09_e667_f3bc_c908);
    let mut counts = [0; 2];
    for i in 0..200_000 {
        let mut pick = |n: u64| (next() >> 8) % n;
        // Up to 2^30 the kernel divides in two steps.
        let den = match pick(5) {
            0 => (1 << 30) - 1 - pick(3),
            1 => (1 << 30) + pick(3),
            2 => 1 + pick(1 << 30),
            3 => 1 + pick(5000),
            _ => 1 + pick(1 << 35),
        };
        let eb = [0, den, pick(den + 1), den - 1 - pick(den.min(3))][pick(4) as usize];
        let ec = [0, den - eb, pick(den - eb + 1)][pick(3) as usize];
        let limit = if i % 2 == 0 { 1 << 16 } else { 1 << 32 };
        let mut value = || {
            let v = [
                0,
                limit - 1,
                65535,
                65536,
                pick(limit),
                pick(limit) & !65535,
            ];
            v[pick(6) as usize].min(limit - 1) as u32
        };
        let (a, b, c) = (value(), value(), value());
        let (lo, hi) = (a.min(b).min(c), a.max(b).max(c));
        let scale = f32::from_bits((1.0 / den as f32).to_bits() + pick(7) as u32 - 3);
        let w = Weights::with_scale(eb, ec, den, scale);
        let Some((k, r)) = w.floor_of(a, b, c, lo, hi) else {
            // Such an area takes the slow path.
            assert!(den >= 1 << 30, "{a} {b} {c} {eb} {ec} {den}");
            continue;
        };
        let [ia, ib, ic, ieb, iec, iden] =
            [a.into(), b.into(), c.into(), eb, ec, den].map(i128::from);
        let sum = ia * iden + ieb * (ib - ia) + iec * (ic - ia);
        assert_eq!(
            (i128::from(k), i128::from(r)),
            (sum.div_euclid(iden), sum.rem_euclid(iden)),
            "{a} {b} {c} {eb} {ec} {den}"
        );
        counts[usize::from(den < 1 << 30)] += 1;
    }
    assert!(counts.iter().all(|&n| n > 30_000), "{counts:?}");
}

/// Remainders placed just past the margin, where the f64 error is largest
/// relative to the distance from a truncation boundary.
#[test]
fn fast_interpolation_margin_holds_next_to_integer_boundaries() {
    use fast_interpolation::{Weights, reference};
    fn inverse(a: u64, m: u64) -> Option<u64> {
        let (mut r0, mut r1, mut t0, mut t1) = (m as i128, a as i128, 0i128, 1i128);
        while r1 != 0 {
            let q = r0 / r1;
            (r0, r1) = (r1, r0 - q * r1);
            (t0, t1) = (t1, t0 - q * t1);
        }
        (r0 == 1).then(|| t0.rem_euclid(m as i128) as u64)
    }
    let mut seed = 0xa409_3822_299f_31d0u64;
    let mut next = move || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let mut checked = 0;
    for _ in 0..if cfg!(debug_assertions) {
        20_000
    } else {
        200_000
    } {
        let den = (1 << 20) + next() % ((1 << 31) - (1 << 20));
        let a = next() as u32;
        let b = next() as u32;
        if a == b {
            continue;
        }
        let diff = u64::from(a.abs_diff(b));
        let Some(inv) = inverse(diff % den, den) else {
            continue;
        };
        // eb * |b - a| = target (mod den) for a remainder near the margin.
        let margin = (den >> (50 - (32 - a.max(b).leading_zeros() as i32))) + 1;
        // Half next to the margin, half far inside it, where a smaller
        // margin would accept values the f64 steps round across.
        let near = if next() % 2 == 0 {
            margin.saturating_sub(2) + next() % 5
        } else {
            1 + next() % (1 << (next() % u64::from(64 - margin.leading_zeros())))
        };
        let target = if next() % 2 == 0 {
            near
        } else {
            den - near.min(den - 1)
        };
        let target = if b >= a { target } else { (den - target) % den };
        let eb = (u128::from(target) * u128::from(inv) % u128::from(den)) as u64;
        let w = Weights::new(eb, 0, den);
        if let Some(got) = w.integer(a, b, a) {
            checked += 1;
            let want = reference(&w, a.into(), b.into(), a.into()) as u32;
            assert_eq!(got, want, "a={a} b={b} eb={eb} den={den}");
        }
    }
    assert!(checked > 1000, "{checked}");
}

/// Random triangles reach every interpolation case: grid-aligned slivers put
/// many values exactly on integer and binary32 boundaries, nearby depths sit
/// within the f64 error margin, guard-band triangles exceed 2^32 in area and
/// STQ spans signs and binades. The GPU must match the f64 reference.
#[test]
fn device_interpolation_matches_scalar_across_random_triangles() {
    let mut next = random(0x243f_6a88_85a3_08d3);
    let mut devices: Vec<_> = devices()
        .into_iter()
        .map(|(name, make)| {
            let mut gpu = Reference::new().unwrap();
            gpu.enable_compute();
            (name, make(), gpu)
        })
        .collect();
    let mut scalar = Reference::new().unwrap();
    for (frame, depth, format, window) in [
        (0, 0, 19, false),
        (1, 1, 27, true),
        (2, 2, 20, true),
        (10, 10, 2, false),
        (0, 10, 19, true),
    ] {
        let mut scenes = Vec::new();
        for _ in 0..3000 {
            let size = match next() % 4 {
                0 => 16 * (1 + next() % 4),
                1 => 16 * (1 + next() % 64),
                2 => 1 + next() % 2048,
                _ => 16 * (256 + next() % 3840),
            };
            let (cx, cy) = (48 + next() % 960, 80 + next() % 928);
            let grid = next().is_multiple_of(2);
            // Short mantissas and small integers land exactly on rounding
            // boundaries far more often than random bits.
            let short = next().is_multiple_of(2);
            let clustered = next().is_multiple_of(3);
            let base_z = next() as u32;
            // Gouraud, texture, fog and UV bits of PRIM.
            let flags = [8, 16, 32, 256]
                .into_iter()
                .filter(|_| next().is_multiple_of(2))
                .sum::<u64>();
            let ztst = if next().is_multiple_of(4) {
                2 + next() % 2
            } else {
                1
            };
            let st_exp = 117 + next() % 14;
            let q_exp = 123 + next() % 6;
            let sign = next().is_multiple_of(4);
            let span = [1, 2, 4, 10][(next() % 4) as usize];
            // Binary32 bits up to `span - 1` binades below `exp`.
            let single = |bits: u64, exp: u64, negative: bool| {
                let mantissa = (bits >> 8) & if short { 0x78_0000 } else { 0x7f_ffff };
                u64::from(negative) << 31 | (exp - bits % span) << 23 | mantissa
            };
            let mut vertices = [[0u64; 6]; 3];
            for v in &mut vertices {
                let offset = |bits: u64| (bits % (size + 1)) as i64 - (size / 2) as i64;
                let mut x = (cx as i64 + offset(next())).clamp(0, 65535) as u64;
                let mut y = (cy as i64 + offset(next())).clamp(0, 65535) as u64;
                if grid {
                    (x, y) = (x & !15, y & !15);
                }
                let z = if clustered {
                    u64::from(base_z.wrapping_add((next() % 64) as u32))
                } else if short {
                    (next() & 0xf) << (next() % 29)
                } else {
                    next() & 0xffff_ffff
                };
                let rgba = if short {
                    next() & 0x0f0f_0f0f
                } else {
                    next() & 0xffff_ffff
                };
                let s_negative = sign && next().is_multiple_of(2);
                let q_negative = sign && next().is_multiple_of(8);
                let st =
                    single(next(), st_exp, s_negative) | single(next(), st_exp, s_negative) << 32;
                let uv = (next() % 16384) | (next() % 16384) << 16;
                *v = [
                    x,
                    y,
                    z,
                    rgba,
                    st,
                    single(next(), q_exp, q_negative) | uv << 32,
                ];
            }
            scenes.push((flags, ztst, vertices));
        }
        let draw = |gs: &mut Reference| {
            gs.reset();
            gradient_scene(gs, frame, depth, format, window);
            for &(flags, ztst, vertices) in &scenes {
                gs.reg(0x47, 0x10000 | ztst << 17);
                gs.reg(0, 3 | flags);
                for [x, y, z, rgba, st, q_uv] in vertices {
                    gs.reg(1, rgba | (q_uv & 0xffff_ffff) << 32);
                    gs.reg(2, st);
                    gs.reg(3, q_uv >> 32);
                    gs.reg(10, (rgba & 255) << 56);
                    gs.reg(5, x | y << 16 | z << 32);
                }
            }
        };
        draw(&mut scalar);
        for (name, device, gpu) in &mut devices {
            draw(gpu);
            // Past 2048 draws, 64 lanes load a tile's bin words in two steps.
            assert!(gpu.raster.as_ref().unwrap().batch.records().len() > 2048);
            let mut device = device.lock().unwrap();
            assert!(device.stage(gpu));
            present(&mut *device, gpu);
            assert!(
                device.memory() == scalar.debug_vram(),
                "{frame} {depth} {format} {window} on {name}"
            );
        }
    }
}

#[test]
fn a_pass_ends_at_4096_records() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    gs.reg(0x4c, 1 << 16);
    gs.reg(0x40, 63 << 16 | 31 << 48);
    gs.reg(0, 6);
    for i in 0..5000u64 {
        let (x, y) = (i & 31, i >> 5 & 15);
        gs.reg(1, 0x80000000 | i);
        gs.reg(5, (x * 16) | ((y * 16) << 16));
        gs.reg(5, ((x + 1) * 16) | (((y + 1) * 16) << 16));
    }
    let mut s = Submission::default();
    s.stage(&mut gs, true, |_, _| {});
    let passes: Vec<_> = s.passes().iter().map(|pass| [pass[0], pass[1]]).collect();
    assert_eq!(passes, [[0, 4096], [4096, 904]]);
}

#[test]
fn gpu_backend_resolves_without_cpu_replay_and_syncs_only_demanded_pages() {
    let mock = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&mock)));
    let mut cpu = Reference::new().unwrap();

    for gs in [&mut gpu, &mut cpu] {
        // Queue GPU draws across two distinct framebuffer pages (page 0 and page 1).
        gs.reg(0x4c, 2 << 16);
        gs.reg(0x40, 127 << 16 | 63 << 48);
        gs.reg(0, 6);
        gs.reg(1, 0x80112233);
        gs.reg(5, 0);
        gs.reg(5, (64 * 16) | (32 * 16) << 16); // page 0 only
        gs.reg(1, 0x80445566);
        gs.reg(5, 64 * 16);
        gs.reg(5, (128 * 16) | (32 * 16) << 16); // page 1 only

        // Disjoint upload to page 10 must NOT flush the open batch!
        gs.reg(0x50, (320 | 1 << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, 8 | 8 << 32);
        gs.reg(0x53, 0);
        for i in 0..32 {
            gs.upload(0xdeadbeef_00000000 | i);
        }
    }
    assert_eq!(mock.lock().unwrap().batches.len(), 0);

    for gs in [&mut gpu, &mut cpu] {
        // A variable-filter AA1 triangle uses only page 0. Its fringe
        // can extrapolate Q, so it must use the scalar texture path.
        gs.reg(0x14, 32);
        gs.reg(6, 1 << 14);
        gs.reg(0, 3 | 16 | 128);
        gs.reg(1, 0x3f800000_80abcdef);
        gs.reg(5, 16 | 16 << 16);
        gs.reg(5, 64 | 16 << 16);
        gs.reg(5, 64 | 64 << 16);
    }
    // Resolved once on GPU, and copied back ONLY page 0 (leaving page 1 unmirrored on GPU!).
    assert_eq!(mock.lock().unwrap().batches.len(), 1);
    assert_eq!(mock.lock().unwrap().copied_pages, 1);

    // Final checkpoint syncs remaining unmirrored page 1 and matches CPU oracle byte-for-byte.
    assert!(gpu.checkpoint_vram());
    assert_eq!(mock.lock().unwrap().copied_pages, 2);
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

#[test]
fn wide_coords_perspective_sprites_lines_tight_textures_and_gpu_uploads_defer_and_match() {
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    let mut cpu = Reference::new().unwrap();

    for gs in [&mut gpu, &mut cpu] {
        // Seed texture at pages 0..20 (640x64, base 0, width 10) and render to base 200*32?
        // Base in FRAME_1 is in units of 2048 words (pages); base 70 = page 70 (y=224 equivalent).
        gs.reg(0x50, (10 << 16) << 32);
        gs.reg(0x51, 0);
        gs.reg(0x52, 128 | 64 << 32);
        gs.reg(0x53, 0);
        for i in 0..4096u64 {
            gs.upload(i.wrapping_mul(0x9e3779b97f4a7c15) | 0x80000000_80000000);
        }

        // Framebuffer at page 70 (width 10 = 640px), Z buffer at page 210, scissor 640x224.
        gs.reg(0x4c, 70 | 10 << 16);
        gs.reg(0x4e, 210);
        gs.reg(0x47, 0x30000);
        gs.reg(0x40, 639 << 16 | 223 << 48);
        gs.reg(0x42, 0x44);
        gs.reg(0x14, 32);
        // Declare huge TW=10, TH=9 (1024x512) texture at base 0 (which would span pages 0..160
        // and falsely overlap FB page 70 without tight texel bounds!), CLAMP mode 1.
        gs.reg(6, 10 << 14 | 10 << 26 | 9 << 30 | 1 << 34);
        gs.reg(8, 5);

        // 1) Guard-band triangle with coordinates outside i16 (-45000..+55000, extent 100000 > 32767)
        // using XYOFFSET = (45000, 45000).
        gs.reg(0x18, 45000 | 45000 << 32);
        gs.reg(0, 3 | 8 | 16);
        for (rx, ry, z, c, u, v) in [
            (0u64, 44900u64, 100u64, 0x80ff2040u64, 32u64, 32u64),
            (65535, 45200, 500, 0x8020ff80, 1024, 256),
            (45500, 65535, 300, 0x804080ff, 512, 800),
        ] {
            gs.reg(1, c | u64::from(1.0f32.to_bits()) << 32);
            gs.reg(3, u | v << 16);
            gs.reg(5, rx | ry << 16 | z << 32);
        }

        // 2) Perspective-textured SPRITE (kind=6, FST=0) with uninitialized Q on vertex 0.
        gs.reg(0x18, 0);
        gs.reg(0, 6 | 16 | 64);
        gs.reg(1, 0x80808080 | u64::from(f32::NAN.to_bits()) << 32);
        gs.reg(
            2,
            u64::from(0.01f32.to_bits()) | u64::from(0.01f32.to_bits()) << 32,
        );
        gs.reg(5, (16 * 16) | (16 * 16) << 16 | 600 << 32);
        gs.reg(1, 0x60c0a090 | u64::from(2.0f32.to_bits()) << 32);
        gs.reg(
            2,
            u64::from(0.18f32.to_bits()) | u64::from(0.16f32.to_bits()) << 32,
        );
        gs.reg(5, (140 * 16) | (110 * 16) << 16 | 600 << 32);

        // 3) Gouraud + Textured + Depth + Blended LINE and LINESTRIP (kind=1 and kind=2).
        gs.reg(0, 2 | 8 | 16 | 64 | 256);
        for (px, py, z, c, u, v) in [
            (
                10u64 * 16 + 3,
                12u64 * 16 + 7,
                700u64,
                0x80ff00ffu64,
                16u64,
                16u64,
            ),
            (220 * 16 + 11, 95 * 16 + 2, 750, 0x5000ffff, 800, 400),
            (45 * 16 + 5, 180 * 16 + 13, 800, 0x70ffff00, 300, 700),
            (45 * 16 + 5, 180 * 16 + 13, 810, 0x80ffffff, 320, 720),
        ] {
            gs.reg(1, c);
            gs.reg(3, u | v << 16);
            gs.reg(5, px | py << 16 | z << 32);
        }

        // 4) HOST->LOCAL upload directly into the active render target (page 70 = block 70*32 = 2240)!
        // Must queue as an ordered GPU upload pass without triggering a mid-field GPU resolve!
        gs.reg(0x50, (2240 | 10 << 16) << 32);
        gs.reg(0x51, (8 << 32) | (8 << 48));
        gs.reg(0x52, 32 | 16 << 32);
        gs.reg(0x53, 0);
        for i in 0..256u64 {
            gs.upload(0xff112233_ff445566 ^ i.wrapping_mul(0x0102030405060708));
        }

        // 5) Draw another blended sprite over the uploaded region to verify pass ordering!
        gs.reg(0, 6 | 64);
        gs.reg(1, 0x40804020);
        gs.reg(5, 0);
        gs.reg(5, (64 * 16) | (48 * 16) << 16 | 900 << 32);
    }

    // Zero mid-field GPU resolves occurred despite wide coords, STQ sprite, LINESTRIP,
    // tight-bounded 1024x512 texture, and HOST->LOCAL upload into the active target!
    assert_eq!(backend.lock().unwrap().batches.len(), 0);

    // Resolve and verify 3 ordered passes (draw -> upload -> draw) + 100% byte-for-byte VRAM equality!
    assert!(gpu.checkpoint_vram());
    let batches = backend.lock().unwrap().batches.clone();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].len(), 3);
    assert_ne!(batches[0][1][3] & 32768, 0);
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

/// Bisect a capture recorded with `OBELISK_PS2_GPU_RECORD` (named by
/// `OBELISK_GS_CASE`) to the first entry whose result on a device differs
/// from the CPU rasterizer, then print that draw's state and changed pixels.
#[test]
#[ignore = "needs OBELISK_GS_CASE, a ps2-debug OBELISK_PS2_GPU_RECORD capture"]
fn recorded_case_matches_devices() {
    for (name, make) in devices() {
        recorded_case_matches(&name, &make);
    }
}

/// Compare each completed picture as well as all GS memory. A later
/// clear can otherwise hide a bad draw. Waiting for the picture after
/// every field is intentional here and changes the cost of a replay.
#[test]
#[ignore = "needs OBELISK_GS_CASE, a private PS2 GS recording and a compute device"]
fn recorded_scanouts_match_devices() {
    use emu_common::state::{State, Stream};
    let dir = std::env::var("OBELISK_GS_CASE").expect("set OBELISK_GS_CASE");
    let case = Recording::read_from(&dir).unwrap();
    let backends = devices();
    assert!(!backends.is_empty(), "no GS device available for replay");
    for (name, make) in backends {
        let mut cpu = Reference::new().unwrap();
        let mut gpu = Reference::new().unwrap();
        for gs in [&mut cpu, &mut gpu] {
            gs.state(&mut Stream::Read(&case.state)).unwrap();
        }
        let device = make();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        let mut fields = 0;
        for &(op, value) in &case.ops {
            if op != op::SCANOUT {
                cpu.replay(op, value);
                gpu.replay(op, value);
                continue;
            }
            let mut dev = device.lock().unwrap();
            assert!(dev.stage(&mut gpu));
            let bob = value != 0;
            start_picture(&mut *dev, &gpu, bob);
            let picture = dev.picture();
            let (width, height) = cpu.size();
            assert_eq!(picture.len(), width * height);
            let mut expected = vec![0; picture.len()];
            cpu.scanout(&mut expected, bob);
            assert!(picture == expected, "scanout {fields} on {name}");
            assert!(
                dev.memory() == cpu.debug_vram(),
                "memory at scanout {fields} on {name}"
            );
            fields += 1;
        }
        assert!(fields > 0, "recording contains no scanout");
        eprintln!("{fields} pictures and memory snapshots match on {name}");
    }
}

fn recorded_case_matches(name: &str, make: &device::Make) {
    use emu_common::state::{State, Stream};
    let dir = std::env::var("OBELISK_GS_CASE").expect("set OBELISK_GS_CASE");
    let case = Recording::read_from(&dir).unwrap();
    // The probe flushes the GPU batch at each scanout. Match it so the
    // replay forms the same passes.
    let prefix = |n: usize, gpu: bool| {
        let mut gs = Reference::new().unwrap();
        gs.state(&mut Stream::Read(&case.state)).unwrap();
        let device = gpu.then(|| {
            let device = make();
            gs.attach_backend(Box::new(std::sync::Arc::clone(&device)));
            device
        });
        for &(op, value) in &case.ops[..n] {
            match &device {
                Some(d) if op == op::SCANOUT => assert!(d.lock().unwrap().stage(&mut gs)),
                _ => gs.replay(op, value),
            }
        }
        gs
    };
    let vram = |n: usize, gpu: bool| prefix(n, gpu).debug_vram().to_vec();
    let total = case.ops.len();
    let fields = case.ops.iter().filter(|e| e.0 == op::SCANOUT).count();
    // GPU races can pass once. OBELISK_GS_REPEAT reruns the whole capture.
    let repeat = std::env::var("OBELISK_GS_REPEAT").map_or(1, |n| n.parse().unwrap());
    let cpu = vram(total, false);
    if (0..repeat).all(|_| vram(total, true) == cpu) {
        eprintln!("{total} entries over {fields} fields match in {repeat} runs on {name}");
        return;
    }
    let (mut good, mut bad) = (0, total);
    while bad - good > 1 {
        let mid = good + (bad - good) / 2;
        if vram(mid, false) == vram(mid, true) {
            good = mid;
        } else {
            bad = mid;
        }
    }
    let (op, value) = case.ops[good];
    let field = case.ops[..good]
        .iter()
        .filter(|e| e.0 == op::SCANOUT)
        .count();
    eprintln!(
        "{name}: entry {good} of {total} (field {field} of {fields}) op={op:#x} value={value:#018x}"
    );
    let mut gs = prefix(good, true);
    gs.finish();
    let r = gs.raster.as_mut().unwrap();
    let regs = r.regs;
    let vertices = r.vertices;
    let before = r.batch.records().len();
    gs.replay(op, value);
    gs.finish();
    let r = gs.raster.as_ref().unwrap();
    for record in &r.batch.records()[before.min(r.batch.records().len())..] {
        eprintln!("record {record:08x?}");
    }
    let ctx = (regs[0] >> 9) as usize & 1;
    for (name, id) in [
        ("PRIM", 0),
        ("PRMODECONT", 0x1a),
        ("TEX0", 6 + ctx),
        ("CLAMP", 8 + ctx),
        ("TEX1", 0x14 + ctx),
        ("XYOFFSET", 0x18 + ctx),
        ("TEXCLUT", 0x1c),
        ("SCANMSK", 0x22),
        ("TEXA", 0x3b),
        ("FOGCOL", 0x3d),
        ("SCISSOR", 0x40 + ctx),
        ("ALPHA", 0x42 + ctx),
        ("DIMX", 0x44),
        ("DTHE", 0x45),
        ("COLCLAMP", 0x46),
        ("TEST", 0x47 + ctx),
        ("PABE", 0x49),
        ("FBA", 0x4a + ctx),
        ("FRAME", 0x4c + ctx),
        ("ZBUF", 0x4e + ctx),
    ] {
        eprintln!("{name:>10} {:#018x}", regs[id]);
    }
    for v in vertices {
        eprintln!(
            "vertex x={} y={} z={:#x} rgba={:#010x} uv={:?} stq={:08x?} fog={}",
            v.x, v.y, v.z, v.rgba, v.uv, v.stq, v.fog
        );
    }
    let (cpu, gpu) = (vram(bad, false), vram(bad, true));
    let words: Vec<usize> = (0..cpu.len() / 4)
        .filter(|w| cpu[4 * w..4 * w + 4] != gpu[4 * w..4 * w + 4])
        .collect();
    // Name the changed pixels in this context's frame and depth buffers.
    let mut names = std::collections::HashMap::new();
    for (label, surface) in [
        ("frame", Surface::frame(regs[0x4c + ctx])),
        (
            "depth",
            Surface::frame(
                regs[0x4e + ctx] & 511
                    | (regs[0x4c + ctx] & 63 << 16)
                    | (0x30 | regs[0x4e + ctx] >> 24 & 15) << 24,
            ),
        ),
    ] {
        for y in 0..1024 {
            for x in 0..surface.width.max(64) * 64 / 64 {
                names
                    .entry(surface.address(x, y).0)
                    .or_insert((label, x, y));
            }
        }
    }
    eprintln!("{} words differ", words.len());
    for &w in words.iter().take(24) {
        let word = |m: &[u8]| u32::from_le_bytes(m[4 * w..4 * w + 4].try_into().unwrap());
        eprintln!(
            "word {w:#08x} page {:3} {:?} gpu={:#010x} cpu={:#010x}",
            w >> 11,
            names.get(&w),
            word(&gpu),
            word(&cpu)
        );
    }
    panic!("{name} differs from the CPU rasterizer at entry {good}");
}

/// Time a capture (named by `OBELISK_GS_CASE`) on the CPU rasterizer and on
/// Metal, report the GS device time, and require identical local memory.
/// `OBELISK_GS_REPEAT=N` replays the GPU side N times.
#[cfg(all(target_os = "macos", feature = "reference"))]
#[test]
#[ignore = "needs OBELISK_GS_CASE, a ps2-debug OBELISK_PS2_GPU_RECORD capture"]
fn recorded_case_gpu_time() {
    use emu_common::state::{State, Stream};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    let dir = std::env::var("OBELISK_GS_CASE").expect("set OBELISK_GS_CASE");
    let case = Recording::read_from(&dir).unwrap();
    let fields = case.ops.iter().filter(|e| e.0 == op::SCANOUT).count();
    let mut cpu = Reference::new().unwrap();
    cpu.state(&mut Stream::Read(&case.state)).unwrap();
    let start = Instant::now();
    for &(op, value) in &case.ops {
        cpu.replay(op, value);
    }
    let expected = cpu.debug_vram().to_vec();
    let cpu_ms = start.elapsed().as_secs_f64() * 1e3;
    eprintln!("cpu: {fields} fields in {cpu_ms:.1} ms");
    let repeat = std::env::var("OBELISK_GS_REPEAT").map_or(1, |n| n.parse().unwrap());
    for run in 0..repeat {
        let mut gs = Reference::new().unwrap();
        gs.state(&mut Stream::Read(&case.state)).unwrap();
        let mut scanout = crate::metal::Scanout::new_headless_gs(false).unwrap();
        scanout.enable_gs_timing();
        let metal = Arc::new(Mutex::new(scanout));
        gs.attach_backend(Box::new(Arc::clone(&metal)));
        let start = Instant::now();
        for &(op, value) in &case.ops {
            if op == op::SCANOUT {
                assert!(metal.lock().unwrap().stage_gs(&mut gs));
            } else {
                gs.replay(op, value);
            }
        }
        let same = gs.debug_vram() == expected.as_slice();
        let wall_ms = start.elapsed().as_secs_f64() * 1e3;
        let (nanos, buffers) = metal.lock().unwrap().take_gs_time();
        let gpu_ms = nanos as f64 / 1e6;
        eprintln!(
            "metal run {run}: wall {wall_ms:.1} ms, device {gpu_ms:.1} ms ({:.2} ms/field) in {buffers} command buffers",
            gpu_ms / fields.max(1) as f64
        );
        assert!(same, "Metal local memory differs from the CPU replay");
    }
}

/// A device takes the blocks of a pass in any order, but all changes to one
/// block in guest order.
#[test]
fn transfers_to_one_block_share_a_pass_in_guest_order() {
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    let mut cpu = Reference::new().unwrap();
    for gs in [&mut gpu, &mut cpu] {
        // A pending sprite over page 0 makes later uploads there GPU work.
        sprite(gs, 0);
        // Block 0 twice, then block 1, with no draw in between. The second
        // transfer leaves half of the first one.
        for (i, (x, width)) in [(0, 8), (0, 4), (8, 8)].into_iter().enumerate() {
            send(gs, 1 << 16, [x, 0], [width, 8], i as u64);
        }
    }
    assert!(gpu.checkpoint_vram());
    let passes = backend.lock().unwrap().batches.concat();
    assert_eq!((passes[0][3] >> 16, passes[1][1]), (2, 3), "{passes:?}");
    assert_eq!(passes.len(), 2, "{passes:?}");
    assert_eq!(backend.lock().unwrap().followers, 1);
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

/// Fill 64 x 32 pixels at the start of a page.
fn sprite(gs: &mut Reference, page: u64) {
    gs.reg(0x4c, page | 1 << 16);
    gs.reg(0x4e, 1 << 32);
    gs.reg(0x40, 63 << 16 | 31 << 48);
    gs.reg(0, 6);
    gs.reg(1, 0x8011_2233 + page);
    gs.reg(5, 0);
    gs.reg(5, (64 * 16) | (32 * 16) << 16);
}

/// Copy texels from `from` in the surface of a TEX0 to `to` in a target that
/// starts at page 0 and is eight pages wide.
fn copy_texels(gs: &mut Reference, tex: u64, from: [u64; 2], to: [u64; 2], [w, h]: [u64; 2]) {
    let corner = |[x, y]: [u64; 2]| (x * 16) | ((y * 16) << 16);
    gs.reg(6, tex | 9 << 26 | 9 << 30 | 1 << 34 | 1 << 35);
    gs.reg(0x4c, 8 << 16);
    gs.reg(0x4e, 1 << 32);
    gs.reg(0x40, 511 << 16 | 2047 << 48);
    gs.reg(0, 6 | 16 | 256);
    for [dx, dy] in [[0, 0], [w, h]] {
        gs.reg(3, corner([from[0] + dx, from[1] + dy]));
        gs.reg(5, corner([to[0] + dx, to[1] + dy]));
    }
}

/// Copy the 64 x 32 texels of page `from` to page `to` of that target.
fn copy_page(gs: &mut Reference, from: u64, to: u64) {
    let to = [to % 8 * 64, to / 8 * 32];
    copy_texels(gs, (32 * from) | (1 << 14), [0; 2], to, [64, 32]);
}

/// The test device and every real one, with a call that ends a field.
type Field = Box<dyn FnMut(&mut Reference)>;
fn backends() -> Vec<(String, Box<dyn GsBackend>, Field)> {
    let mut found: Vec<(String, Box<dyn GsBackend>, Field)> = Vec::new();
    for residency in [GsResidency::OnContextDestroy, GsResidency::BeforeFrontend] {
        let device = SoftGpu::with(residency);
        found.push((
            format!("the test device, {residency:?}"),
            Box::new(std::sync::Arc::clone(&device)),
            Box::new(move |gs| device.lock().unwrap().stage(gs)),
        ));
    }
    for (name, make) in devices() {
        let device = make();
        found.push((
            name,
            Box::new(std::sync::Arc::clone(&device)),
            Box::new(move |gs| assert!(device.lock().unwrap().stage(gs))),
        ));
    }
    found
}

/// A game that streams its textures through one buffer draws from every
/// version of it. One pass can hold them all.
#[test]
fn draws_sample_each_version_of_a_page_in_one_pass() {
    // Change two parts of page 400 and copy it, each time to another page.
    let scene = |gs: &mut Reference, count: u64| {
        for i in 0..count {
            send(gs, 12800 | 1 << 16, [i % 3 * 8, i % 5], [24, 9], i);
            send(gs, 12800 | 1 << 16, [40, i % 23], [3, 9], i);
            copy_page(gs, 400, 1 + i % 120);
        }
    };
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    copy_page(&mut gpu, 400, 0);
    scene(&mut gpu, 100);
    assert!(gpu.checkpoint_vram());
    let passes = backend.lock().unwrap().batches.concat();
    let counts: Vec<_> = passes.iter().map(|pass| pass[1]).collect();
    // The first copy samples the page before any transfer. Of two transfers
    // without a draw between them, only the first keeps its 32 blocks.
    assert_eq!((counts.len(), counts[1]), (2, 101), "{counts:?}");
    assert_eq!(backend.lock().unwrap().kept, 100 * 32);
    for (name, backend, mut field) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        // More versions than one batch has maps for, and a pass in two parts.
        for count in [3, 100, 700] {
            for gs in [&mut gpu, &mut cpu] {
                copy_page(gs, 400, 0);
                scene(gs, count);
            }
            field(&mut gpu);
            for gs in [&mut gpu, &mut cpu] {
                scene(gs, count);
            }
            assert!(gpu.debug_vram() == cpu.debug_vram(), "{count} on {name}");
        }
    }
}

/// A pass samples what the CPU put into page 400 before a transfer replaces
/// it. The pass before samples what the page had at first.
#[test]
fn a_page_replaced_by_the_cpu_and_by_a_transfer_keeps_each_version() {
    for (name, backend, _) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        for gs in [&mut gpu, &mut cpu] {
            copy_page(gs, 400, 0);
            copy_page(gs, 0, 1);
            copy_page(gs, 401, 2);
            // Pages 402 and 403 to pages 400 and 401 on the CPU, twice.
            for _ in 0..2 {
                gs.reg(0x50, 12864 | 2 << 16 | (12800 | 2 << 16) << 32);
                gs.reg(0x51, 0);
                gs.reg(0x52, 128 | 32 << 32);
                gs.reg(0x53, 2);
            }
            copy_page(gs, 400, 3);
            send(gs, 12800 | 2 << 16, [0; 2], [128, 32], 1);
            copy_page(gs, 400, 4);
            copy_page(gs, 401, 5);
        }
        // Only versions that a draw samples need a copy.
        let batch = &gpu.raster.as_ref().unwrap().batch;
        let copies = (batch.passes(), batch.copies());
        assert_eq!(copies, (vec![0, 1], [2, 1]), "{name}");
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{name}");
    }
}

#[test]
fn a_pass_ends_when_its_slots_run_out() {
    // Each transfer changes four pages that the draw before it samples. After
    // 128 of them, a draw can sample above the depth that it writes.
    let scene = |gs: &mut Reference, above: bool| {
        for i in 0..150 {
            let to = [i % 32 * 16, i / 32 * 16];
            copy_texels(gs, 12800 | 2 << 14, [56, 24], to, [16, 16]);
            if above && i == 128 {
                gs.reg(0x47, 0x30000);
                gs.reg(0x4e, 256 | 1 << 24);
                let palette = 9600 << 37 | 1 << 61;
                gs.reg(
                    6,
                    8192 | 1 << 14 | 27 << 20 | 6 << 26 | 5 << 30 | 1 << 34 | palette,
                );
                gs.reg(3, 0);
                gs.reg(5, 0);
                gs.reg(3, (64 * 16) | ((32 * 16) << 16));
                gs.reg(5, (64 * 16) | ((32 * 16) << 16) | 0x12_3456 << 32);
                gs.reg(0x47, 0);
            }
            send(gs, 12800 | 2 << 16, [56, 24], [16, 16], i);
        }
    };
    for above in [false, true] {
        let backend = SoftGpu::new();
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
        scene(&mut gpu, above);
        assert!(gpu.checkpoint_vram());
        let backend = backend.lock().unwrap();
        let passes = backend.batches.concat();
        // The next to need one of the 512 slots starts another pass. It has
        // no draws before the 129th transfer that sample the same pages.
        let draws: Vec<_> = passes.iter().filter(|pass| pass[3] & 32768 == 0).collect();
        assert_eq!((passes.len(), draws.len()), (4, 2));
        assert_eq!((draws[0][1], draws[1][1]), (129, 21 + u32::from(above)));
        assert_eq!(backend.kept, (149 * 4 + usize::from(above)) * 32);
    }
    for (name, backend, _) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        for above in [false, true] {
            scene(&mut gpu, above);
            scene(&mut cpu, above);
            assert!(gpu.debug_vram() == cpu.debug_vram(), "{above} on {name}");
        }
    }
}

/// A page that draws sample above their depth keeps those bits, and only
/// those, for as long as a pass writes depth there.
#[test]
fn a_texture_above_depth_leaves_the_depth_readable() {
    let scene = |gs: &mut Reference, i: u64| {
        let quad = |gs: &mut Reference, z: u64, x: u64| {
            gs.reg(3, x * 16);
            gs.reg(5, x * 16);
            gs.reg(3, (64 * 16) | (32 * 16) << 16);
            gs.reg(5, (64 * 16) | (32 * 16) << 16 | z << 32);
        };
        let texture = |page: u64, format: u64| {
            let palette = 256 << 37 | 1 << 61;
            (32 * page) | (1 << 14) | format << 20 | 6 << 26 | 5 << 30 | 1 << 34 | 1 << 35 | palette
        };
        // The palette, and a texture in the high byte of the depth buffer.
        send(gs, 256 | 1 << 16, [0; 2], [16, 16], i);
        send(gs, 128 | 1 << 16 | 27 << 24, [0; 2], [64, 32], i + 1);
        gs.reg(0x40, 63 << 16 | 31 << 48);
        gs.reg(0x47, 0x30000);
        gs.reg(0x4e, 4 | 1 << 24);
        gs.reg(0x4c, 1 << 16);
        gs.reg(6, texture(4, 27));
        gs.reg(0, 6 | 16 | 256);
        quad(gs, 0x12_3456 + i, 0);
        // Sample the depth that this wrote, in both of its formats.
        gs.reg(0x4e, 1 << 32);
        for (page, format) in [(1, 0), (2, 49)] {
            gs.reg(0x4c, page | 1 << 16);
            gs.reg(6, texture(4, format));
            gs.reg(0, 6 | 16 | 256);
            quad(gs, 0, 8);
        }
        // Change the high byte by drawing, with the low bits masked, and draw
        // above the depth again.
        gs.reg(0x4c, 4 | 1 << 16 | 0xff_ffff << 32);
        gs.reg(0, 6);
        gs.reg(1, (0x11 + i) << 24);
        quad(gs, 0, 16);
        for masked in [0, 1, 0, 0] {
            gs.reg(0x4e, 4 | 1 << 24 | masked << 32);
            gs.reg(0x4c, 3 | 1 << 16);
            gs.reg(6, texture(4, 27));
            gs.reg(0, 6 | 16 | 256);
            quad(gs, 0x65_4321 * i, 24 * masked);
        }
    };
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    scene(&mut gpu, 0);
    assert!(gpu.checkpoint_vram());
    // Three passes draw above that depth. The last has two such draws, and
    // one copy of the page for both.
    assert_eq!(backend.lock().unwrap().kept, 3 * 32);
    for (name, backend, mut field) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        for i in 0..6 {
            for gs in [&mut gpu, &mut cpu] {
                scene(gs, 2 * i);
                scene(gs, 2 * i + 1);
            }
            if i % 2 == 0 {
                field(&mut gpu);
            } else {
                assert!(gpu.debug_vram() == cpu.debug_vram(), "{i} on {name}");
            }
        }
    }
}

/// Pending draws compare with a depth buffer in local memory, even if they
/// never write it. The CPU cannot put other contents there before they ran.
#[test]
fn a_copy_into_a_depth_buffer_waits_for_draws_that_test_it() {
    let scene = |gs: &mut Reference| {
        // A depth buffer in page 4 from the CPU, and other contents for it.
        send(gs, 128 | 1 << 16 | 48 << 24, [0; 2], [64, 32], 1);
        send(gs, 512 | 1 << 16 | 48 << 24, [0; 2], [64, 32], 2);
        gs.reg(0x40, 63 << 16 | 31 << 48);
        gs.reg(0x47, 0x5_0000);
        gs.reg(0x4c, 1 << 16);
        gs.reg(0x4e, 4 | 1 << 32);
        gs.reg(0, 6);
        for (color, z) in [(0x8000_00ff, 0x7000_0000u64), (0x80ff_0000, 0x9000_0000)] {
            gs.reg(1, color);
            gs.reg(5, z << 32);
            gs.reg(5, (64 * 16) | (32 * 16) << 16 | z << 32);
            gs.reg(
                0x50,
                512 | 1 << 16 | 48 << 24 | (128 | 1 << 16 | 48 << 24) << 32,
            );
            gs.reg(0x51, 0);
            gs.reg(0x52, 64 | 32 << 32);
            gs.reg(0x53, 2);
        }
    };
    for (name, backend, _) in backends() {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        scene(&mut gpu);
        scene(&mut cpu);
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{name}");
    }
    let mut gpu = Reference::new().unwrap();
    gpu.enable_compute();
    let mut cpu = Reference::new().unwrap();
    scene(&mut gpu);
    scene(&mut cpu);
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

/// Send a random draw, transfer or copy to both machines. All of them share
/// 26 pages, so that most change what pending ones read or write.
fn random_work(
    next: &mut impl FnMut() -> u64,
    targets: &mut Option<[u64; 6]>,
    pair: [&mut Reference; 2],
) {
    let mut pick = |n: u64| (next() >> 8) % n;
    let kind = pick(20);
    if kind < 13 {
        let draw = RandomDraw::new(next, targets.filter(|_| kind != 0));
        *targets = Some(draw.targets);
        for gs in pair {
            draw.send(gs);
            if kind == 1 {
                // Blend a line over earlier work on the second context.
                gs.reg(0, 1 | 128 | 1 << 9);
                gs.reg(5, 0x8000 | 0x8000 << 16);
                gs.reg(5, 0x8100 | 0x8100 << 16);
            }
        }
        return;
    }
    let mut surface = || {
        let format = TRANSFER_FORMATS[pick(13) as usize];
        // Whole pages, or a few rows of a palette.
        let base = [32 * pick(24), pick(26 * 32)][pick(2) as usize];
        (base | (1 + pick(4)) << 16 | format << 24, format)
    };
    let ((dst, format), (src, _)) = (surface(), surface());
    let (w, h) = [(8, 2), (16, 16), (1 + pick(90), 1 + pick(60))][pick(3) as usize];
    let at = [(); 2].map(|()| pick(3) * pick(40));
    let [dx, dy] = at.map(|v| if w == 8 { v & !7 } else { v });
    let [sx, sy] = [pick(40), pick(40)];
    // A copy within memory needs one size of pixel.
    let blit = kind == 19;
    let src = if blit {
        src & 0xff_ffff | format << 24
    } else {
        0
    };
    let words = ((w * h) as usize * Surface::transfer(dst).bits()).div_ceil(64);
    let data: Vec<u64> = (0..words).map(|_| next()).collect();
    // A draw can come in the middle of the data.
    let cut = (next() as usize >> 8) % (4 * words);
    let page = (next() >> 8) % 24;
    for gs in pair {
        gs.reg(0x50, src | dst << 32);
        gs.reg(0x51, sx | sy << 16 | dx << 32 | dy << 48);
        gs.reg(0x52, w | h << 32);
        gs.reg(0x53, 2 * u64::from(blit));
        if !blit {
            for (i, &word) in data.iter().enumerate() {
                if i == cut {
                    sprite(gs, page);
                }
                gs.upload(word);
            }
        }
    }
}

#[test]
fn random_draws_transfers_and_copies_of_the_same_pages_match_scalar() {
    // One more test device, which never ends a field, counts what passes hold.
    let counter = SoftGpu::new();
    let mut found = backends();
    found.push((
        "the counter".into(),
        Box::new(std::sync::Arc::clone(&counter)),
        Box::new(|_| ()),
    ));
    for (name, backend, mut field) in found {
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        let mut next = random(0x9b05_688c_2b3e_6c1f);
        let mut targets = None;
        for i in 0..3000 {
            random_work(&mut next, &mut targets, [&mut gpu, &mut cpu]);
            match next() % 40 {
                0 => field(&mut gpu),
                1 => assert!(gpu.frontend_boundary()),
                _ => (),
            }
            if i % 60 == 59 {
                let same = gpu.debug_vram() == cpu.debug_vram();
                assert!(same, "one of 60 commands before {i} on {name}");
            }
        }
        assert!(gpu.has_backend(), "{name}");
    }
    let counter = counter.lock().unwrap();
    let counts = [counter.kept, counter.followers];
    assert!(counts[0] > 1000 && counts[1] > 100, "{counts:?}");
}

/// The machine goes on alone after a device fails, with everything that the
/// batch still held.
#[test]
fn losing_the_device_among_random_commands_keeps_every_pixel() {
    let mut next = random(0x5be0_cd19_137e_2179);
    for i in 0..60 {
        let device =
            SoftGpu::with([GsResidency::OnContextDestroy, GsResidency::BeforeFrontend][i % 2]);
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        let mut targets = None;
        for _ in 0..20 {
            random_work(&mut next, &mut targets, [&mut gpu, &mut cpu]);
        }
        // From here on the device fails, with nothing in it that the machine
        // does not have.
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{i}");
        device.lock().unwrap().lost = true;
        for _ in 0..40 {
            random_work(&mut next, &mut targets, [&mut gpu, &mut cpu]);
        }
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{i}");
        assert!(!gpu.has_backend());
    }
}

#[test]
fn fixed_lod_selects_the_minification_filter_at_zero_and_magnification_below_it() {
    let mut gs = Reference::new().unwrap();
    let tex = 32 | 1 << 14 | 1 << 26 | 1 << 35;
    let source = Surface::texture(tex);
    gs.write(source, 0, 0, 0xff);
    gs.write(source, 1, 0, 0xff0000);
    gs.reg(6, tex);
    gs.reg(0, 0x110);
    gs.display[0] = 1;
    gs.display[7] = 10 << 9;
    gs.display[8] = 1 << 32;
    for (bias, mag, min, linear) in [
        (0xfff, 0, 1, false),
        (0x800, 1, 0, true),
        (0, 1, 0, false),
        (1, 0, 1, true),
        (0x7ff, 1, 0, false),
    ] {
        gs.reg(0x14, 1 | mag << 5 | min << 6 | bias << 32);
        gs.reg(3, 16 | 8 << 16);
        gs.reg(5, 0);
        let mut out = [0; 2];
        gs.scanout(&mut out, false);
        assert_eq!(out[0], if linear { 0xff7f007f } else { 0xff0000ff });
    }
}

#[test]
fn explicit_mip_levels_follow_both_tables_and_blend_before_texture_modulation() {
    let mut gs = Reference::new().unwrap();
    let base = 32u64 | 1 << 14 | 6 << 26 | 6 << 30 | 3 << 34;
    gs.reg(0, 0x110);
    gs.reg(6, base);
    gs.reg(0x4c, 1 << 16);
    let desc = |n: u64| (32 * (n + 1)) | (1 << 14);
    gs.reg(0x34, desc(1) | desc(2) << 20 | desc(3) << 40);
    gs.reg(0x36, desc(4) | desc(5) << 20 | desc(6) << 40);
    let dst = Surface::frame(1 << 16);
    for n in 0..=6 {
        gs.write(Surface::texture(desc(n)), 0, 0, (n as u32 + 1) * 32);
    }
    // LCM=1, MXL=6. Level 7 clamps to the last addressable level.
    for (filter, k, expect) in [
        (2, 0, 32),
        (2, 7, 32),
        (2, 9, 64),
        (2, 48, 128),
        (2, 64, 160),
        (2, 112, 224),
        (3, 24, 80),
    ] {
        gs.reg(0x14, 1 | 6 << 2 | filter << 6 | k << 32);
        gs.reg(3, 0);
        gs.reg(5, 0);
        assert_eq!(gs.read(dst, 0, 0), expect, "MMIN={filter} K={k}");
    }
    // Interpolate 64 and 192 before MODULATE, not their saturated outputs.
    gs.write(Surface::texture(desc(0)), 0, 0, 64);
    gs.write(Surface::texture(desc(1)), 0, 0, 192);
    gs.reg(6, base & !(3 << 34));
    gs.reg(1, 0xff);
    gs.reg(0x14, 1 | 6 << 2 | 3 << 6 | 8 << 32);
    gs.reg(5, 0);
    assert_eq!(gs.read(dst, 0, 0), 255);
}

#[test]
fn variable_mip_level_uses_absolute_q_scale_and_signed_bias() {
    let mut gs = Reference::new().unwrap();
    gs.reg(0, 0x10);
    gs.reg(6, 32 | 1 << 14 | 3 << 26 | 3 << 30 | 3 << 34);
    gs.reg(0x34, (64 | 1 << 14) | ((96 | 1 << 14) << 20));
    gs.reg(0x4c, 1 << 16);
    for n in 0..=2 {
        gs.write(
            Surface::texture((32 * (n + 1)) | 1 << 14),
            0,
            0,
            n as u32 + 1,
        );
    }
    for (q, shift, k, expected) in [
        (1.0f32, 0, 0, 1),
        (0.5, 0, 0, 2),
        (-0.5, 0, 0, 2),
        (0.5, 1, 0, 3),
        (0.5, 1, 0xff0, 2),
        (2.0, 1, 0, 1),
    ] {
        gs.reg(0x14, 2 << 2 | 2 << 6 | shift << 19 | k << 32);
        gs.reg(1, (q.to_bits() as u64) << 32);
        gs.reg(2, 0);
        gs.reg(5, 0);
        assert_eq!(
            gs.read(Surface::frame(1 << 16), 0, 0),
            expected,
            "Q={q} L={shift} K={k}"
        );
    }
}

#[test]
fn mip_levels_track_device_writes_and_restore_guest_texture_state() {
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    check_mip_levels(gpu, || assert!(backend.lock().unwrap().batches.is_empty()));
    for (device, make) in devices() {
        eprintln!("Checking mip levels on {device}");
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(make()));
        check_mip_levels(gpu, || {});
    }
}

fn check_mip_levels(mut gpu: Reference, before_resolve: impl FnOnce()) {
    let mut cpu = Reference::new().unwrap();
    for gs in [&mut gpu, &mut cpu] {
        gs.reg(0x40, 63 << 16 | 31 << 48);
        gs.reg(0, 0);
        for (page, color) in [(1, 0x40), (2, 0xc0)] {
            gs.reg(0x4c, page | 1 << 16);
            gs.reg(1, color);
            gs.reg(5, 0);
        }
        gs.reg(0x4c, 1 << 16);
        gs.reg(0, 0x110);
        let base = 32 | 1 << 14 | 6 << 26 | 6 << 30 | 3 << 34;
        let lod = 1 | 1 << 2 | 2 << 6 | 16 << 32;
        gs.reg(6, base);
        gs.reg(8, 5);
        gs.reg(0x34, 64 | 1 << 14);
        gs.reg(0x14, lod);
        gs.reg(3, 0);
        gs.reg(5, 0);
        let r = gs.raster.as_ref().unwrap();
        assert_eq!((r.regs[6], r.regs[8], r.regs[0x14]), (base, 5, lod));
    }
    before_resolve();
    let batch = &gpu.raster.as_ref().unwrap().batch;
    assert_eq!(batch.records().len(), 3);
    assert_eq!(batch.records()[2][30] & 0x3fff, 64);
    assert!(batch.passes().len() >= 2);
    // A scalar blend needs both of the levels that the device just wrote.
    for gs in [&mut gpu, &mut cpu] {
        gs.reg(0x14, 1 | 1 << 2 | 3 << 6 | 8 << 32);
        gs.reg(5, 16);
    }
    assert!(gpu.debug_vram() == cpu.debug_vram());
    assert!(gpu.has_backend());
    let dst = Surface::frame(1 << 16);
    assert_eq!(cpu.read(dst, 0, 0), 0xc0);
    assert_eq!(cpu.read(dst, 1, 0), 0x80);
}

#[test]
fn perspective_filter_crosses_magnification_threshold_without_changing_strip_state() {
    let mut gs = Reference::new().unwrap();
    let tex = 32 | 1 << 14 | 1 << 26 | 3 << 34;
    let source = Surface::texture(tex);
    gs.write(source, 0, 0, 0xff);
    gs.write(source, 1, 0, 0xff0000);
    gs.reg(6, tex);
    gs.reg(0, 16 | 2);
    gs.reg(0x4c, 1 << 16);
    gs.reg(0x40, 63 << 16 | 31 << 48);
    gs.reg(0x14, 1 << 6);
    for (x, q) in [(0, 2.0_f32), (4, 0.5), (5, 0.5)] {
        let half = u64::from((q * 0.5).to_bits());
        gs.reg(1, u64::from(q.to_bits()) << 32);
        gs.reg(2, half | half << 32);
        gs.reg(5, x * 16);
    }
    let dst = Surface::frame(1 << 16);
    for (x, expected) in [0xff0000, 0xff0000, 0xff0000, 0x7f007f, 0x7f007f]
        .into_iter()
        .enumerate()
    {
        assert_eq!(gs.read(dst, x, 0), expected, "x={x}");
    }
}

#[test]
fn automatic_mip_levels_use_storage_blocks_and_respect_later_writes() {
    let mut gs = Reference::new().unwrap();
    // A square 256x256 occupies 256 blocks at 8 bits, 512 at
    // 16 bits, and 1024 in a word surface, including high fields.
    let base = 0x3fe0;
    for (psm, blocks) in [
        (0, 1024),
        (1, 1024),
        (2, 512),
        (19, 256),
        (20, 128),
        (27, 1024),
    ] {
        let tex = base | 4 << 14 | psm << 20 | 8 << 26 | 8 << 30;
        gs.reg(0x15, 512 | 6 << 2 | 2 << 6);
        gs.reg(0x34, 91);
        gs.reg(0x37, 92);
        gs.reg(7, tex);
        let pair = |b: u64, w: u64| ((base + b) & 0x3fff) | w << 14;
        let expected = pair(blocks, 2)
            | pair(blocks + blocks / 4, 1) << 20
            | pair(blocks + blocks / 4 + blocks / 16, 1) << 40;
        let raster = gs.raster.as_ref().unwrap();
        assert_eq!(raster.regs[0x35], expected, "PSM={psm}");
        assert_eq!((raster.regs[0x34], raster.regs[0x37]), (91, 92));
        // MIPTBP1 remains a normal writable register, even with MTBA set.
        gs.reg(0x35, 77);
        assert_eq!(gs.raster.as_ref().unwrap().level(1, 1).0 & 16383, 77);
        gs.reg(0x15, 0);
        gs.reg(7, tex);
        assert_eq!(gs.raster.as_ref().unwrap().regs[0x35], 77);
    }
}

#[test]
fn feedback_between_gpu_draws_is_visible_to_a_later_texture_read_and_replay() {
    let device = SoftGpu::new();
    let mut backends: Vec<Box<dyn GsBackend>> = vec![Box::new(device.clone())];
    for (name, make) in devices() {
        eprintln!("feedback device {name}");
        backends.push(Box::new(make()));
    }
    let expected = 0x8011_2233 + 4;
    for backend in backends {
        let mut gs = Reference::new().unwrap();
        gs.attach_backend(backend);
        gs.start_recording();
        let work = packet::packets_of(|gs| {
            sprite(gs, 4);
            sprite(gs, 6);
            sprite(gs, 8);
        });
        assert!(gs.enable_threaded());
        gs.packet(&work);
        gs.display[0] = 2;
        gs.display[9] = 4 | 1 << 9;
        gs.display[10] = 63 << 32 | 31 << 44;
        gs.display[11] = (6 * 32) | (1 << 14) | (1 << 20);
        gs.display[12] = 63 << 32;
        assert!(gs.feedback_line(0));
        copy_page(&mut gs, 6, 3);
        let recorded = gs.take_recording().unwrap();
        assert!(gs.checkpoint_vram());
        let target = Surface {
            base: 32 * 3,
            width: 1,
            format: 0,
        };
        assert_eq!(gs.read(target, 0, 0), expected);
        assert_eq!(gs.read(target, 63, 0), expected);
        assert_eq!(gs.read(target, 0, 1), expected + 2);
        let mut replay = Reference::new().unwrap();
        for (id, val) in recorded.ops {
            replay.replay(id, val);
        }
        assert!(replay.debug_vram() == gs.debug_vram());
    }
    assert!(!device.lock().unwrap().batches.is_empty());
}

#[test]
fn uv_coordinates_still_select_mip_levels_from_q() {
    let mut gs = Reference::new().unwrap();
    gs.reg(0, 0x110);
    gs.reg(0x4c, 1 << 16);
    let tex = 32 | 1 << 14 | 6 << 26 | 6 << 30 | 3 << 34;
    gs.reg(6, tex);
    gs.reg(0x34, 64 | 1 << 14);
    gs.reg(0x14, 1 << 2 | 2 << 6);
    let dst = Surface::frame(1 << 16);
    gs.write(Surface::texture(tex), 4, 0, 0x80224466);
    gs.write(Surface::texture(64 | 1 << 14), 2, 0, 0x80664422);
    for (q, expected) in [(1.0f32, 0x80224466), (0.5, 0x80664422), (-0.5, 0x80664422)] {
        gs.reg(1, u64::from(q.to_bits()) << 32);
        gs.reg(3, 4 * 16);
        gs.reg(5, 0);
        assert_eq!(gs.read(dst, 0, 0), expected, "Q={q}");
    }
}

#[test]
fn uv_lod_interpolates_q_before_selecting_the_filter() {
    let mut gs = Reference::new().unwrap();
    gs.reg(0, 0x113);
    gs.reg(0x14, 1 << 5); // dynamic LOD, magnification linear, reduction nearest.
    let r = gs.raster.as_ref().unwrap();
    let with_q = |q: f32| Vertex {
        stq: [0, 0, q.to_bits()],
        ..Vertex::default()
    };
    let mut v = [with_q(2.0), with_q(0.5), with_q(0.5)];
    assert!(r.uses_lod(0));
    assert!(r.uniform_lod(0, 3, &mut v).is_none());
    let p = r.interpolate(v, 0.25, 0.25, 0);
    assert_eq!(f32::from_bits(p.stq[2]), 1.25);
    assert!(r.choose(0, p.stq[2]).linear);
    v[0] = with_q(0.25);
    assert!(!r.uniform_lod(0, 3, &mut v).unwrap().linear);
    // Sprites use the second corner's Q even if the first has a different LOD.
    v[0] = with_q(2.0);
    assert!(!r.uniform_lod(0, 6, &mut v[..2]).unwrap().linear);
}

#[test]
fn automatic_mip_addresses_respect_storage_limits() {
    let mut gs = Reference::new().unwrap();
    for fmt in [0, 1, 2, 19, 20, 27, 36, 44] {
        gs.reg(0x14, 512);
        gs.reg(0x34, 91);
        gs.reg(6, 16 << 14 | fmt << 20 | 10 << 26 | 10 << 30);
        assert_eq!(
            gs.raster.as_ref().unwrap().regs[0x34] == 91,
            !matches!(fmt, 2 | 19 | 20),
            "format {fmt}"
        );
    }
}

#[test]
fn aa1_ignores_points_and_sprites_and_queues_untextured_edges() {
    fn check(mut gpu: Reference, pending: impl FnOnce()) {
        let mut cpu = Reference::new().unwrap();
        for (gs, flag) in [(&mut gpu, 128), (&mut cpu, 0)] {
            gs.reg(0x4c, 1 << 16);
            gs.reg(0x40, 63 << 16 | 31 << 48);
            gs.reg(0, flag);
            gs.reg(1, 0x40112233);
            gs.reg(5, 0);
            // PRMODE supplies AA1 while PRIM still selects the primitive.
            gs.reg(0x1a, 0);
            gs.reg(0x1b, flag);
            gs.reg(0, 6);
            gs.reg(1, 0x80445566);
            gs.reg(5, 16 | 16 << 16);
            gs.reg(5, 64 | 64 << 16);
        }
        pending();
        assert_eq!(gpu.raster.as_ref().unwrap().batch.records().len(), 2);
        assert!(gpu.checkpoint_vram());
        assert!(gpu.debug_vram() == cpu.debug_vram());
        for gs in [&mut gpu, &mut cpu] {
            gs.reg(0x1b, 128);
            gs.reg(0x42, 0x44);
            for kind in 1..=5 {
                gs.reg(0, kind);
                gs.reg(5, 8);
                gs.reg(5, 64);
                if kind > 2 {
                    gs.reg(5, 64 << 16 | 8);
                }
            }
        }
        assert_eq!(gpu.raster.as_ref().unwrap().batch.records().len(), 5);
        assert!(gpu.checkpoint_vram());
        assert!(gpu.debug_vram() == cpu.debug_vram());
    }
    let backend = SoftGpu::new();
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&backend)));
    check(gpu, || assert!(backend.lock().unwrap().batches.is_empty()));
    for (device, make) in devices() {
        eprintln!("Checking AA1 on {device}");
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(make()));
        check(gpu, || {});
    }
}

fn antialias_targets(gs: &mut Reference) -> (Surface, Surface) {
    gs.reg(0x4c, 2 << 16);
    gs.reg(0x4e, 8);
    gs.reg(0x40, 127 << 16 | 63 << 48);
    gs.reg(0x42, 0x44); // (Cs - Cd) * As + Cd
    gs.reg(0x47, 0x50000); // Z >= destination
    gs.reg(1, 0x80808080);
    (
        Surface::frame(2 << 16),
        Surface {
            base: 8 * 32,
            width: 2,
            format: 48,
        },
    )
}

#[test]
fn aa1_lines_mix_both_minor_axis_samples_without_writing_depth() {
    for vertical in [false, true] {
        let mut gs = Reference::new().unwrap();
        let (fb, z) = antialias_targets(&mut gs);
        let xy = |a, b| if vertical { (b, a) } else { (a, b) };
        let (x, y) = xy(2, 2);
        gs.write(z, x, y, 99);
        gs.reg(0, 1 | 128);
        for i in [1, 4] {
            let (x, y) = xy(i * 16, 24);
            gs.reg(5, (x | y << 16) as u64 | 17 << 32);
        }
        assert_eq!(gs.read(fb, x, y), 0);
        assert_eq!(gs.read(z, x, y), 99);
        for (i, j) in [(1, 1), (1, 2), (2, 1), (3, 2)] {
            let (x, y) = xy(i, j);
            assert_eq!(gs.read(fb, x, y), 0x40404040);
            assert_eq!(gs.read(z, x, y), 0);
        }
        let (x, y) = xy(4, 1);
        assert_eq!(gs.read(fb, x, y), 0);
    }
}

#[test]
fn aa1_triangle_has_full_depth_inside_and_extrapolates_the_fringe() {
    for reversed in [false, true] {
        let mut gs = Reference::new().unwrap();
        let (fb, z) = antialias_targets(&mut gs);
        gs.reg(0, 3 | 8 | 128);
        let mut vertices = [
            (24, 16, 0x80808080),
            (88, 16, 0x80c0c0c0),
            (24, 80, 0x80808080),
        ];
        if reversed {
            vertices.swap(1, 2);
        }
        for (x, y, c) in vertices {
            gs.reg(1, c);
            gs.reg(5, x | y << 16 | 17 << 32);
        }
        assert_eq!(gs.read(fb, 1, 2), 0x403c3c3c);
        assert_eq!(gs.read(fb, 2, 2), 0x80888888);
        assert_eq!(gs.read(fb, 0, 2), 0);
        assert_eq!(gs.read(z, 1, 2), 0);
        assert_eq!(gs.read(z, 2, 2), 17);
    }
}

#[test]
fn aa1_blended_alpha_is_preserved_and_coverage_precedes_the_alpha_test() {
    let mut gs = Reference::new().unwrap();
    let (fb, _) = antialias_targets(&mut gs);
    gs.reg(0, 2 | 64 | 128);
    gs.reg(1, 0x20808080);
    gs.reg(5, 24 << 16);
    gs.reg(5, 32 | 24 << 16);
    assert_eq!(gs.read(fb, 1, 1), 0x20202020);
    gs.reg(1, 0x80808080);
    gs.reg(0x47, 0x409); // alpha == 64
    gs.reg(5, 64 | 24 << 16);
    assert_eq!(gs.read(fb, 2, 1), 0x40404040);
    gs.reg(0x47, 0x809);
    gs.reg(5, 96 | 24 << 16);
    assert_eq!(gs.read(fb, 4, 1), 0);
}

#[test]
fn aa1_extrapolated_texture_reaches_a_page_beyond_all_three_corners() {
    let mut gs = Reference::new().unwrap();
    gs.reg(6, 2 << 14 | 7 << 26 | 5 << 30);
    // U runs from texel 0 to 48 between X=1.5 and X=2.5. The
    // half-covered pixel at (3,2) needs texel 72 on the next page.
    let v = |x, y, u| Vertex {
        x,
        y,
        uv: [u, 0],
        ..Vertex::default()
    };
    let vertices = [v(24, 32, 0), v(40, 32, 48 * 16), v(24, 48, 0)];
    for flag in [0, 128] {
        gs.reg(0, 3 | 16 | 256 | flag);
        let draw = gs.raster.as_ref().unwrap().draw(3, &vertices);
        for exact in [false, true] {
            let pages = draw.footprint([(1, 3), (2, 3)], exact).pages();
            assert_eq!(pages.texture.0[0] & 2 != 0, flag != 0);
        }
    }
}

#[test]
fn aa1_queues_signed_interpolation_and_preserves_depth_on_the_fringe() {
    fn draw(gs: &mut Reference) {
        gradient_scene(gs, 0, 0, 19, false);
        gs.reg(0x47, 0x30000);
        let mut next = random(0x84e2_a1fd_6137_04ba);
        for i in 0..96 {
            // Short edges in both directions. A subpixel offset makes
            // the fringe cover samples outside the interpolation domain.
            let x = 16 * (6 + next() % 44);
            let y = 16 * (6 + next() % 44);
            let mut vertices = [(x + 5, y + 4), (x + 3, y + 90), (x + 112, y + 8)];
            if i % 2 == 0 {
                vertices.swap(0, 1);
            }
            let line = i % 3 == 0;
            let flags = [8, 8 | 16, 16 | 256, 32 | 64, 16 | 32 | 8, 16 | 256 | 64 | 8][i / 2 % 6];
            gs.reg(0, (if line { 1 } else { 3 }) | 128 | flags);
            for (j, (x, y)) in vertices
                .into_iter()
                .take(if line { 2 } else { 3 })
                .enumerate()
            {
                // Include a Q sign change and UV underflow. At some
                // corners the interpolated color exceeds a byte.
                let q = [0.125f32, -0.5, 2.0][j];
                let st = [0.0f32, 0.25, 1.0][j].to_bits() as u64;
                let u = [0, 1600, 112][j];
                let c = [0x8000ff00, 0x80ff0000, 0x408080ff][j];
                gs.reg(1, c | u64::from(q.to_bits()) << 32);
                gs.reg(2, st | st << 32);
                gs.reg(3, u | (1600 - u) << 16);
                gs.reg(10, (next() & 255) << 56);
                gs.reg(5, x | y << 16 | next() << 32);
            }
        }
    }
    let mut scalar = Reference::new().unwrap();
    draw(&mut scalar);
    let mut check = |mut gpu: Reference| {
        draw(&mut gpu);
        assert!(gpu.raster.as_ref().unwrap().batch.records().len() >= 96);
        assert!(gpu.checkpoint_vram());
        assert!(gpu.debug_vram() == scalar.debug_vram());
    };
    let mut gpu = Reference::new().unwrap();
    gpu.attach_backend(Box::new(SoftGpu::new()));
    check(gpu);
    for (name, make) in devices() {
        eprintln!("AA1 edge interpolation on {name}");
        let mut gpu = Reference::new().unwrap();
        gpu.attach_backend(Box::new(make()));
        check(gpu);
    }
}

#[test]
fn aa1_fringe_crossing_a_page_blends_with_the_queued_destination() {
    let mut cpu = Reference::new().unwrap();
    let mut gpu = Reference::new().unwrap();
    let device = SoftGpu::new();
    gpu.attach_backend(Box::new(std::sync::Arc::clone(&device)));
    let fb = Surface::frame(2 << 16);
    for gs in [&mut gpu, &mut cpu] {
        antialias_targets(gs);
        gs.reg(0x47, 0);
        gs.reg(0, 0);
        gs.reg(1, 0x00404040);
        gs.reg(5, (64 * 16) | 2 << 20);
        gs.reg(0, 1 | 128);
        gs.reg(1, 0x80808080);
        // The center is outside the scissor. Only the widened sample lands inside.
        gs.reg(0x40, 64 | 64 << 16 | 2 << 32 | 2 << 48);
        for y in [1, 4] {
            gs.reg(5, (63 * 16 + 8) | y << 20);
        }
        assert_eq!(gs.read(fb, 64, 2), 0x40606060);
        assert_eq!(gs.read(fb, 63, 2), 0);
    }
    assert!(gpu.checkpoint_vram());
    assert!(gpu.debug_vram() == cpu.debug_vram());
}

#[test]
fn an_intervening_draw_invalidates_an_idle_image_transfer() {
    let mut queued = Reference::new().unwrap();
    queued.enable_compute();
    let mut scalar = Reference::new().unwrap();
    for (gs, deferred) in [(&mut queued, true), (&mut scalar, false)] {
        gs.reg(0x50, 1 << 48);
        gs.reg(0x51, 0);
        gs.reg(0x52, 4 | 1 << 32);
        gs.reg(0x53, 0);
        gs.upload(0x11223344_55667788);
        let batch = &gs.raster.as_ref().unwrap().batch;
        assert!(batch.is_empty() && batch.transfer_checked && !batch.gpu_transfer);
        // Draw into the remainder of the same upload. The next word
        // must reach local memory after the sprite, even with no TRXDIR.
        gs.reg(0x4c, 1 << 16);
        gs.reg(0, 6);
        gs.reg(1, 0x98765432);
        gs.reg(5, 0);
        gs.reg(5, 64 | 16 << 16);
        let batch = &gs.raster.as_ref().unwrap().batch;
        assert_eq!(!batch.is_empty(), deferred);
        if deferred {
            assert!(!batch.transfer_checked);
        }
        gs.upload(0xaabbccdd_eeff0123);
    }
    assert!(queued.debug_vram() == scalar.debug_vram());
    let surface = Surface::transfer(1 << 16);
    assert_eq!(queued.read(surface, 0, 0), 0x98765432);
    assert_eq!(queued.read(surface, 2, 0), 0xeeff0123);
    assert_eq!(queued.read(surface, 3, 0), 0xaabbccdd);
}

#[test]
#[cfg(feature = "vulkan")]
fn scanout_limits_fetches_to_visible_display_circuits() {
    let first = 2 << 15 | 10 << 9;
    let second = first | 1 << 43;
    let setup = |pm, a, b, flags| scanout_constants([0, pm, 0, flags], [a, b, 0], true);
    let ps1 = [1, 0x8023, 0, 64];
    assert_eq!(scanout_constants(ps1, [first, first, 0], false)[..4], ps1);
    assert_eq!(setup(0x8023, first, first, 0)[1], 1);
    assert_eq!(setup(0x8023, first, second, 0)[1], 0x8023);
    // Same word, different halfwords. Never collapse just because the
    // first two pixels happen to be equal in a particular field.
    assert_eq!(setup(0x8023, first, first | 8 << 32, 0)[1], 0x8023);
    assert_eq!(setup(0x23, first, second, 0)[1], 2);
    assert_eq!(setup(0xff23, first, second, 0)[1], 1);
    assert_eq!(setup(0xa3, first, second, 0)[1], 0);
    assert_eq!(setup(0x80a3, first, first, 0)[1], 0x80a1);
    assert_eq!(setup(0xa2, first, second, 0)[1], 2);
    assert_eq!(setup(3, 1 << 15, second, 0)[1], 2);
    for (pm, a, b) in [
        (1, first, 0),
        (2, 0, first),
        (3, first, second),
        (0x8023, first, second),
        (3, first | 8 << 15, second | 16 << 32),
    ] {
        assert_ne!(setup(pm, a, b, 0)[3] & 64, 0);
        for bits in [8, 16, 32, 56] {
            assert_eq!(setup(pm, a, b, bits)[3], bits);
        }
    }
    for (a, b) in [
        (first | 1 << 32, second),
        (first, second | 8 << 32),
        (0, second),
        (first, 0),
    ] {
        assert_eq!(setup(0x8023, a, b, 0)[3], 0);
    }
}
