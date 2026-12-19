use super::*;

fn retail() -> Spu {
    let mut s = Spu::new().unwrap();
    s.write16(0x1ac, 4).unwrap();
    s
}

#[test]
fn stereo_drain_splits_at_ring_end_and_pads_after_the_last_sample() {
    let mut s = retail();
    let last = s.samples.len() - 1;
    s.read_sample = last;
    s.num_samples = 3;
    s.samples[last] = [-1, 1];
    s.samples[0] = [-2, 2];
    s.samples[1] = [-3, 3];
    let mut first = [[0; 2]; 2];
    s.drain_audio(&mut first);
    assert_eq!(first, [[-1, 1], [-2, 2]]);
    assert_eq!((s.read_sample, s.num_samples), (1, 1));
    s.drain_audio(&mut first);
    assert_eq!(first, [[-3, 3], [0, 0]]);
    assert_eq!((s.read_sample, s.num_samples), (2, 0));
}

fn control(s: &mut Spu, value: u16) {
    s.write16(0x1aa, value).unwrap();
    s.advance(SAMPLE_TICKS);
}

#[test]
fn scph5501_manual_fifo_capacity_latch_and_continuation() {
    let mut s = retail();
    s.write16(0x1a6, 0x6000).unwrap();
    for value in 0..40 {
        s.write16(0x1a8, 0xa000 + value).unwrap();
    }
    s.write16(0x1aa, 0x8010).unwrap();
    s.advance(767);
    assert_eq!(s.read16(0x1ae), 0);
    s.advance(1);
    assert_eq!(s.read16(0x1ae), 0x410);
    s.advance(TRANSFER_TICKS * 32);
    assert_eq!(s.read16(0x1ae), 0x10);
    assert_eq!(s.read16(0x1a6), 0x6000);
    for i in 0..32 {
        assert_eq!(s.ram[0x18000 + i], 0xa000 + i as u16);
    }
    s.write16(0x1a8, 0xbcde).unwrap();
    s.advance(2 * SAMPLE_TICKS);
    assert_eq!(s.ram[0x18020], 0);
    control(&mut s, 0x8010);
    s.advance(TRANSFER_TICKS);
    assert_eq!(s.ram[0x18020], 0xbcde);
    assert_eq!(s.read16(0x1a8), 0xbcde);
}

#[test]
fn scph5501_transfer_irq_boundary_and_rearm() {
    for count in 1..=8 {
        let mut s = retail();
        s.write16(0x1a4, 0x6200).unwrap();
        s.write16(0x1a6, 0x61ff).unwrap();
        for i in 0..count {
            s.write16(0x1a8, i).unwrap();
        }
        control(&mut s, 0x8050);
        s.advance(TRANSFER_TICKS * u32::from(count));
        assert_eq!(s.take_irq_edge(), count >= 4);
        assert_eq!(s.read16(0x1ae) & 0x40 != 0, count >= 4);
        assert!(!s.take_irq_edge());
        control(&mut s, 0x8000);
        assert_eq!(s.read16(0x1ae) & 0x40, 0);
    }
}

#[test]
fn scph5501_dma_request_direction_and_little_endian_wrap() {
    let mut s = retail();
    s.write16(0x1a6, 0xfffe).unwrap();
    s.write16(0x1a4, 0xffff).unwrap();
    control(&mut s, 0x8060);
    assert_eq!(s.read16(0x1ae), 0x2a0);
    for i in 0..16 {
        s.dma_write(0xc001_c000 + i * 0x20002).unwrap();
    }
    assert!(s.dma_write(0).is_err());
    s.advance(32 * TRANSFER_TICKS);
    assert!(!s.take_irq_edge());
    assert_eq!(
        &s.ram[RAM_WORDS - 8..RAM_WORDS - 4],
        &[0xc000, 0xc001, 0xc002, 0xc003]
    );
    // The capture engine writes zero at the current sample. Verify the
    // transfer farther along the wrapped block, outside that sample.
    assert_eq!(s.ram[23], 0xc01f);
    control(&mut s, 0x8000);
    s.write16(0x1a6, 0xfffe).unwrap();
    control(&mut s, 0x8070);
    assert!(!s.dma_ready(false, true));
    s.advance(32 * TRANSFER_TICKS);
    assert_eq!(s.read16(0x1ae) & 0x3ff, 0x1f0);
    assert!(s.take_irq_edge());
    assert_eq!(s.dma_read(), Ok(0xc001_c000));
    assert_eq!(s.dma_read(), Ok(0xc003_c002));
    assert!(!s.dma_ready(false, true));
}

#[test]
fn register_banks_capture_half_irq_and_reset() {
    let mut s = retail();
    for voice in 0..24 {
        for reg in 0..8 {
            let off = voice * 16 + reg * 2;
            let value = (0x1000 + off) as u16;
            s.write16(off, value).unwrap();
            assert_eq!(s.read16(off), value);
        }
        s.advance(SAMPLE_TICKS);
        assert_eq!(s.read16(0x200 + voice * 4), s.read16(voice * 16) << 1);
    }
    s.reset();
    s.write16(0x1ac, 4).unwrap();
    s.write16(0x19e, 0xff).unwrap();
    s.write16(0x18a, 0x80).unwrap();
    assert_eq!(s.read16(0x19e), 0x7f);
    s.write16(0x1a4, 0x40).unwrap();
    control(&mut s, 0x8040);
    s.advance(255 * SAMPLE_TICKS);
    assert_eq!(s.read16(0x1ae) & 0x840, 0x800);
    s.advance(SAMPLE_TICKS);
    assert!(s.take_irq_edge());
    let ptr = s.ram.as_ptr();
    s.reset();
    assert_eq!(s.ram.as_ptr(), ptr);
    assert_eq!(s.read16(0x1ae), 0);
    assert_eq!(s.read16(0x170), 0);
    assert_eq!(s.read16(0x3fe), 0xffff);
    assert!(!s.take_irq_edge());
    assert!(s.write16(0x1aa, 0x8020).is_err());
    assert_eq!(s.read16(0x1aa), 0);
}

#[test]
fn stopping_dma_discards_unread_and_unwritten_fifo_words() {
    let mut s = retail();
    s.write16(0x1a6, 0x2000).unwrap();
    control(&mut s, 0x8020);
    s.advance(760);
    s.dma_write(0x11223344).unwrap();
    s.write16(0x1aa, 0x8000).unwrap();
    s.advance(8);
    assert_eq!(s.fifo.len, 0);
    assert_eq!(s.ram[0x8000], 0);
    control(&mut s, 0x8030);
    s.advance(32 * TRANSFER_TICKS);
    assert!(s.dma_ready(false, true));
    control(&mut s, 0x8000);
    assert_eq!(s.fifo.len, 0);
}

fn voice_fixture() -> Spu {
    let mut spu = retail();
    spu.ram[0x1000] = 0x0700; // loop start, end and repeat, filter 0 shift 0
    spu.ram[0x1001..0x1008].fill(0x7777);
    for (off, value) in [
        (0x10, 0x3fff),
        (0x12, 0),
        (0x14, 0x1000),
        (0x16, 0x400),
        (0x18, 0x00ff),
        (0x1a, 0x1fc0),
        (0x180, 0x3fff),
        (0x182, 0x3fff),
        (0x1aa, 0xc000),
        (0x188, 2),
    ] {
        spu.write16(off, value).unwrap();
    }
    spu
}

#[test]
fn scph5501_voice_capture_and_stereo_playback() {
    // SCPH-5501 followup13/01SKR, ramp at pitch 1000h. The capture starts
    // with -8 through +7. Check the first three nonzero samples exactly.
    let mut spu = voice_fixture();
    spu.ram[0x1001..0x1008]
        .copy_from_slice(&[0xba98, 0xfedc, 0x3210, 0x7654, 0x4567, 0x0123, 0xcdef]);
    spu.advance(12 * SAMPLE_TICKS);
    assert_eq!(&spu.ram[1026..1029], &[0xdd26, 0xc83e, 0xd037]);
    let mut pcm = [[0; 2]; 12];
    spu.drain_audio(&mut pcm);
    for (&captured, [left, right]) in spu.ram[1024..1036].iter().zip(pcm) {
        let voice = (i32::from(captured as i16) * 0x7ffe) >> 15;
        assert_eq!((left, right), (((voice * 0x7ffe) >> 15) as i16, 0));
    }
    spu.advance(40 * SAMPLE_TICKS);
    assert_ne!(spu.read16(0x19c) & 2, 0);
    assert_eq!(spu.read16(0x1e), 0x400);
    spu.write16(0x18c, 2).unwrap();
    spu.advance(8 * SAMPLE_TICKS);
    assert_eq!(spu.read16(0x1c), 0);
    spu.reset();
    spu.drain_audio(&mut pcm);
    assert_eq!(pcm, [[0; 2]; 12]);
}

#[test]
fn disabled_sample_clock_consumes_key_pulses_and_stops_voice_envelopes() {
    let mut spu = voice_fixture();
    spu.advance(12 * SAMPLE_TICKS);
    assert_ne!(spu.read16(0x1c), 0);

    spu.write16(0x1aa, 0).unwrap();
    spu.write16(0x188, 2).unwrap();
    spu.advance(SAMPLE_TICKS);
    assert_eq!(spu.read16(0x1c), 0);
    spu.write16(0x18c, 2).unwrap();
    spu.advance(SAMPLE_TICKS);
    spu.write16(0x1aa, 0xc000).unwrap();
    spu.advance(12 * SAMPLE_TICKS);
    assert_eq!(spu.read16(0x1c), 0);

    spu.write16(0x188, 2).unwrap();
    spu.advance(12 * SAMPLE_TICKS);
    assert_ne!(spu.read16(0x1c), 0);
}

#[test]
fn voice_predictor_end_and_fetch_irq() {
    let mut spu = voice_fixture();
    // Predictor one decays by 60/64 after a positive impulse.
    spu.ram[0x1000] = 0x0110;
    spu.ram[0x1001..0x1008].fill(0);
    spu.ram[0x1001] = 7;
    spu.write16(0x1a4, 0x401).unwrap();
    spu.write16(0x1aa, 0xc040).unwrap();
    spu.advance(SAMPLE_TICKS);
    assert!(spu.take_irq_edge());
    let mut pcm = [[0; 2]; 32];
    spu.advance(31 * SAMPLE_TICKS);
    spu.drain_audio(&mut pcm);
    assert!(pcm[3][0] > pcm[8][0] && pcm[8][0] > 0);
    assert_eq!(pcm[31], [0, 0]);
    assert_ne!(spu.read16(0x19c) & 2, 0);
}

#[test]
#[ignore = "release benchmark"]
fn desktop_spu_playback_microbenchmark() {
    let mut spu = voice_fixture();
    let settings: [u16; 8] = spu.regs[8..16].try_into().unwrap();
    for voice in 0..24 {
        for (r, value) in settings.iter().copied().enumerate() {
            spu.write16(voice * 16 + r * 2, value).unwrap();
        }
    }
    spu.write16(0x188, u16::MAX).unwrap();
    spu.write16(0x18a, 255).unwrap();
    let mut pcm = [[0; 2]; 735];
    let start = std::time::Instant::now();
    for _ in 0..600 {
        spu.advance(SAMPLE_TICKS * 735);
        spu.drain_audio(&mut pcm);
        std::hint::black_box(&pcm);
    }
    assert!(pcm.iter().any(|s| s[0] != 0));
    eprintln!("24 SPU voices, 441000 stereo frames, {:?}", start.elapsed());
}

#[test]
fn cd_input_has_signed_volume_and_captures_before_mixing() {
    let mut spu = retail();
    for (reg, value) in [
        (0x180, 0x3fff),
        (0x182, 0x3fff),
        (0x1b0, 0x4000),
        (0x1b2, 0x8000),
        (0x1aa, 1),
    ] {
        spu.write16(reg, value).unwrap();
    }
    spu.advance_with_cd(2 * SAMPLE_TICKS, || [2000, -4000]);
    let mut pcm = [[0; 2]; 2];
    spu.drain_audio(&mut pcm);
    assert_eq!(pcm, [[999, 3999]; 2]);
    assert_eq!(spu.ram[1], 2000);
    assert_eq!(spu.ram[513] as i16, -4000);
    spu.write16(0x1aa, 0).unwrap();
    spu.advance_with_cd(SAMPLE_TICKS, || [123, 456]);
    spu.drain_audio(&mut pcm[..1]);
    assert_eq!(pcm[0], [0; 2]);
    assert_eq!(spu.ram[2], 123);
}

#[test]
fn volume_sweeps_clock_idle_voices_and_main_channels_independently() {
    let mut spu = retail();
    // Direct and sweep writes within one sample leave the original level in use.
    spu.write16(0x20, 0x1234).unwrap();
    spu.write16(0x20, 0x807f).unwrap();
    spu.advance(SAMPLE_TICKS);
    assert_eq!(spu.read16(0x208), 0);
    for (reg, direct) in [(0x20, 0x1234), (0x22, 0x6000), (0x180, 0x2000), (0x182, 0)] {
        spu.write16(reg, direct).unwrap();
    }
    spu.advance(SAMPLE_TICKS);
    assert_eq!(spu.read16(0x208), 0x2468);
    assert_eq!(spu.read16(0x20a), 0xc000);
    for (reg, sweep) in [
        (0x20, 0x8000),
        (0x22, 0x9000),
        (0x180, 0xa000),
        (0x182, 0x8030),
    ] {
        spu.write16(reg, sweep).unwrap();
    }
    spu.advance(SAMPLE_TICKS);
    assert_eq!([spu.read16(0x208), spu.read16(0x20a)], [0x5c68, 0x8000]);
    assert_eq!([spu.read16(0x1b8), spu.read16(0x1ba)], [0, 0]);
    spu.advance(SAMPLE_TICKS);
    assert_eq!([spu.read16(0x208), spu.read16(0x1ba)], [0x7fff, 7]);
    spu.write16(0x20, 0xf07f).unwrap();
    spu.advance(12 * SAMPLE_TICKS);
    assert_eq!(spu.read16(0x208), 0x7fff);
}

#[test]
fn reverb_uses_the_guest_delay_memory_and_filters_the_wet_only_output() {
    let mut spu = retail();
    let base = RAM_WORDS - 128;
    spu.write16(0x1a2, (base / 4) as u16).unwrap();
    // With writeback off and both APF coefficients zero the last delay tap
    // plays existing sound RAM. Feed independent stationary left/right values.
    spu.write16(0x1c0 + 2 * 28, 4).unwrap();
    spu.write16(0x1c0 + 2 * 29, 20).unwrap();
    spu.ram[base + 16..base + 64].fill(0x4000);
    spu.ram[base + 80..base + 128].fill(0xe000);
    let before = spu.ram[base..].to_vec();
    for reg in [0x184, 0x186] {
        spu.write16(reg, 0x4000).unwrap();
    }
    for reg in [0x180, 0x182] {
        spu.write16(reg, 0x2000).unwrap();
    }
    spu.advance(64 * SAMPLE_TICKS);
    let mut pcm = [[0; 2]; 64];
    spu.drain_audio(&mut pcm);
    // Center-only interpolation phase passes the input exactly.
    assert_eq!(pcm[48], [0x1000, -0x800]);
    assert_eq!(spu.ram[base..], before);
    spu.reset();
    assert_eq!(spu.ram[base + 16], 0);
    spu.advance(SAMPLE_TICKS);
    spu.drain_audio(&mut pcm[..1]);
    assert_eq!(pcm[0], [0; 2]);
}

#[test]
fn cd_impulse_reaches_only_the_selected_reverb_channel_and_wraps_at_the_base() {
    let mut spu = retail();
    let base = RAM_WORDS - 1024;
    spu.write16(0x1a2, (base / 4) as u16).unwrap();
    for reg in [0x180, 0x182] {
        spu.write16(reg, 0x3fff).unwrap();
    }
    for reg in [0x184, 0x186, 0x1b0, 0x1b2] {
        spu.write16(reg, 0x7fff).unwrap();
    }
    for (reg, value) in [
        (2, 0x7fff),
        (3, 0x7fff),
        (8, 0x7fff),
        (9, 0x7fff),
        (10, 4),
        (11, 132),
        (12, 4),
        (13, 132),
        (18, 65),
        (19, 193),
        (26, 24),
        (27, 152),
        (28, 40),
        (29, 168),
        (30, 0x7fff),
        (31, 0x7fff),
    ] {
        spu.write16(0x1c0 + 2 * reg, value).unwrap();
    }
    spu.write16(0x1aa, 0xc085).unwrap();
    let mut impulse = true;
    spu.advance_with_cd(160 * SAMPLE_TICKS, || {
        if core::mem::take(&mut impulse) {
            [0x6000, 0]
        } else {
            [0; 2]
        }
    });
    let mut pcm = [[0; 2]; 160];
    spu.drain_audio(&mut pcm);
    assert!(pcm[0][0] > 0x5000);
    assert!(pcm[1..].iter().any(|s| s[0] > 0x1000));
    assert!(pcm.iter().all(|s| s[1] == 0));
    assert!(spu.ram[base..].iter().any(|&v| v != 0));
    spu.ram[base - 1] = 0x1357;
    spu.advance(2048 * SAMPLE_TICKS);
    assert_eq!(spu.ram[base - 1], 0x1357);
}

#[test]
fn lazy_samples_match_single_ticks_with_cd_reverb_capture_and_irq() {
    use emu_common::state::{State, Stream};
    for control in [0xc001, 0xc0cf, 0xc021, 0xc031] {
        let mut eager = voice_fixture();
        let mut lazy = voice_fixture();
        for spu in [&mut eager, &mut lazy] {
            spu.write16(0x1a4, 5).unwrap();
            spu.write16(0x1aa, control).unwrap();
            assert_eq!(spu.ticks_to_event(), SAMPLE_TICKS);
        }
        let input = |i: i16| [i.wrapping_mul(1193), i.wrapping_mul(-31)];
        let (mut a, mut b) = (0, 0);
        for ticks in [768, 17, 14327, 82222, 3501] {
            let mut remaining = ticks;
            while remaining != 0 {
                let step = lazy.ticks_to_event().min(remaining);
                if control == 0xc001 && a != 0 {
                    assert_eq!(lazy.ticks_to_event(), u32::MAX);
                }
                lazy.advance_with_cd(step, || {
                    a += 1;
                    input(a)
                });
                for _ in 0..step {
                    eager.advance_with_cd(1, || {
                        b += 1;
                        input(b)
                    });
                }
                assert_eq!(lazy.take_irq_edge(), eager.take_irq_edge());
                assert_eq!(a, b);
                remaining -= step;
            }
        }
        let mut left = vec![0; 1024 * 1024];
        let mut right = left.clone();
        lazy.state(&mut Stream::Write(&mut left)).unwrap();
        eager.state(&mut Stream::Write(&mut right)).unwrap();
        assert!(left == right);
        let mut restored = retail();
        restored.state(&mut Stream::Read(&left)).unwrap();
        assert_eq!(restored.active_voices, lazy.active_voices);
    }
}
