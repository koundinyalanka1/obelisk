use super::*;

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
    gs.reg(0x14, 32);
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
    for full in [false, true] {
        let mut bytes = 0;
        gs.stage(full, |_, data| bytes += data.len());
        assert_eq!(bytes, (4 << 20) + 24);
    }
    gs.write(Surface::frame(2), 0, 0, 1);
    gs.write(Surface::frame(3), 0, 0, 2);
    let mut spans = [(0, 0); 2];
    let mut i = 0;
    gs.stage(false, |offset, data| {
        spans[i] = (offset, data.len());
        i += 1;
    });
    assert_eq!(spans, [(16384, 16384), (4 << 20, 24)]);
    gs.stage(false, |offset, _| assert_eq!(offset, 4 << 20));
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
            if offset > (4 << 20) + 24 {
                commands += 1;
            }
        });
        commands
    };
    assert_eq!(stage(&mut submission, &mut gs, true), 3);
    assert_eq!(submission.grid, [2, 2]);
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
    for gs in [&mut serial, &mut threaded] {
        gs.reg(0x50, (12 << 16 | 64) << 32);
        gs.reg(0x52, 768 | (513 << 32));
        gs.reg(0x53, 0);
        for i in 0..WORDS {
            gs.upload(i | (!i << 32));
        }
        flat_scene(gs);
        gs.reg(0x60, 0xffffffff_00000041);
        gs.reg(0x61, 0);
        gs.reg(0x62, 0xffffffff_00000023);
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
        flat_scene(&mut threaded);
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
        flat_scene(&mut threaded);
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
    let mut submission = Submission::default();
    let mut record = [0u32; 16];
    submission.stage(&mut gs, true, |_, bytes| {
        if bytes.len() == super::batch::RECORD_BYTES {
            for (v, b) in record.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *v = u32::from_le_bytes(*b);
            }
        }
    });
    assert_eq!(submission.grid, [8, 2]);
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
    assert_eq!(submission.grid, [4, 2]);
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
    assert_eq!(submission.count, 2);
    assert_eq!(submission.grid, [4, 2]);
    assert_eq!(
        u32::from_le_bytes(
            gpu.debug_submission().0[(4 << 20) + 24..(4 << 20) + 28]
                .try_into()
                .unwrap()
        ),
        2
    );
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
    for (format, linear, blend) in [(0, 0, 0), (1, 32, 0), (0, 32, 64)] {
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
        assert_eq!(submission.grid, [4, 3]);
        let actual = gpu.raster.as_mut().unwrap();
        actual.checkpoint();
        let expected = scalar.raster.as_ref().unwrap();
        assert!(actual.vram.as_slice() == expected.vram.as_slice());
    }
}

#[test]
fn last_bilinear_tap_can_alias_target_or_require_clamp() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    gs.reg(0x40, 63 << 16 | 31 << 48);
    gs.reg(0x14, 32);
    gs.reg(0, 0x116);
    let mut submission = Submission::default();
    for (target, height, expected) in [(1, 6, [0, 0]), (2, 5, [4, 2]), (2, 6, [4, 2])] {
        gs.reg(0x4c, target | 1 << 16);
        gs.reg(6, 1 << 14 | 6 << 26 | height << 30 | 3 << 34);
        // Last row uses texels 31 and 32. Only the latter is on page one.
        gs.reg(3, 8 | 9 << 16);
        gs.reg(5, 0);
        gs.reg(3, 1032 | 521 << 16);
        gs.reg(5, 1024 | 512 << 16);
        submission.stage(&mut gs, true, |_, _| {});
        assert_eq!(submission.grid, expected);
    }
}

#[test]
fn compute_rejects_feedback_and_wraps_out_of_bounds_texture_samples() {
    let mut gs = Reference::new().unwrap();
    gs.enable_compute();
    gs.reg(0x40, 127 << 16 | 127 << 48);
    gs.reg(0x4c, 2 << 16);
    gs.reg(0x14, 32);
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
    for (base, bias) in [(0, 8), (16352, 8)] {
        draw(&mut gs, base, bias);
        submission.stage(&mut gs, true, |_, _| {});
        assert_eq!(submission.grid, [0; 2]);
    }
    // Pitch includes a second column, but the draw never writes it.
    draw(&mut gs, 32, 8);
    submission.stage(&mut gs, true, |_, _| {});
    assert_eq!(submission.grid, [4, 2]);
    draw(&mut gs, 64, 7);
    submission.stage(&mut gs, true, |_, _| {});
    assert_eq!(submission.grid, [4, 2]);
    draw(&mut gs, 64, 8);
    // A later solid sprite must wait for the pending texture reads.
    gs.reg(0, 6);
    gs.reg(5, (32 * 16) << 16);
    gs.reg(5, 1024 | (1024 << 16));
    submission.stage(&mut gs, true, |_, _| {});
    // A compute barrier orders the dependent draw without CPU replay.
    assert_eq!(submission.count, 2);
    assert_eq!(submission.grid, [4, 2]);
    assert_eq!(
        u32::from_le_bytes(
            gs.debug_submission().0[(4 << 20) + 24..(4 << 20) + 28]
                .try_into()
                .unwrap()
        ),
        4
    );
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
    let mut gs = Reference::new().unwrap();
    const W: usize = 7;
    const H: usize = 5;
    gs.display[8] = ((W - 1) as u64) << 32 | ((H - 1) as u64) << 44;
    gs.display[10] = gs.display[8];
    gs.display[14] = 0x735129;
    for format in [0, 1, 2, 10] {
        gs.display[7] = 511 | (2 << 9) | (format << 15) | (62 << 32) | (30 << 43);
        gs.display[9] = 9 | (3 << 9) | (format << 15) | (126 << 32) | (62 << 43);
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
                            let mut out = [0; W * H + 1];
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
        assert_eq!(submission.grid, [4, 4]);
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
    gs.reg(0x14, 32);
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
        assert_eq!(submission.count, 1);
        assert_eq!(submission.passes[0], [0, 3, 5 << 16, 4 | 4 << 16]);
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
    assert_eq!(submission.passes[0][1], 1);
    for gs in [&mut gpu, &mut scalar] {
        gs.reg(0x50, 1 << 16 | 96 << 32 | 1 << 48);
        gs.reg(0x53, 2);
    }
    submission.stage(&mut gpu, true, |_, _| {});
    assert_eq!(submission.count, 0);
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
        assert_eq!(s.count, 3);
        for (i, pass) in s.passes.iter().take(3).enumerate() {
            assert_eq!(*pass, [i as u32, 1, 0, 0x10001]);
        }
    }
    s.commit();
    s.stage(&mut gs, false, |_, _| {});
    assert_eq!(s.count, 0);
    s.stage(&mut gs, true, |_, _| {});
    assert_eq!(s.count, 3);
    assert_eq!(s.passes[0][1], 2);
}
