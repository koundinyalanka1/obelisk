use super::*;

fn retail() -> Spu {
    let mut s = Spu::new().unwrap();
    s.write16(0x1ac, 4).unwrap();
    s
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
        assert_eq!(s.read16(0x200 + voice * 4), s.read16(voice * 16) << 1);
    }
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
