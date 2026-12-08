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
