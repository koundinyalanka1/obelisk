use super::*;

const BYTE: u32 = 0x88 * 8;
const CROSS: u16 = 1 << 14;
const START: u16 = 1 << 3;
const L3: u16 = 1 << 1;

/// The kernel's setup: 8-bit characters at the standard rate, then /CS on
/// `port` with TX and the /ACK interrupt enabled.
fn port(port: u16) -> Sio0 {
    let mut sio = Sio0::new().unwrap();
    sio.write(8, 2, 0x0d).unwrap();
    sio.write(14, 2, 0x88).unwrap();
    sio.write(10, 2, u32::from(0x1003 | (port << 13))).unwrap();
    sio
}

fn status(sio: &mut Sio0) -> u32 {
    sio.read(4, 4).unwrap()
}

/// Sends a byte, runs it to its end and returns the byte received.
fn send(sio: &mut Sio0, tx: u8) -> u8 {
    sio.write(0, 1, u32::from(tx)).unwrap();
    sio.advance(BYTE).unwrap();
    sio.read(0, 1).unwrap() as u8
}

/// Waits for /ACK and acknowledges it after it rises, as psx-spx advises.
/// Returns whether it came.
fn ack(sio: &mut Sio0) -> bool {
    sio.advance(ACK_DELAY - 1).unwrap();
    assert_eq!(status(sio) & 0x280, 0);
    sio.advance(1).unwrap();
    if status(sio) & 0x80 == 0 {
        sio.advance(ACK_LOW).unwrap();
        return false;
    }
    assert!(sio.take_irq_edge());
    assert_eq!(status(sio) & 0x280, 0x280);
    sio.advance(ACK_LOW).unwrap();
    assert_eq!(status(sio) & 0x280, 0x200);
    sio.write(10, 2, u32::from(sio.ctrl | CR_ACKNOWLEDGE))
        .unwrap();
    assert_eq!(status(sio) & 0x200, 0);
    true
}

fn poll(sio: &mut Sio0) -> (Vec<u8>, Vec<bool>) {
    let mut rx = Vec::new();
    let mut acks = Vec::new();
    for tx in [0x01, 0x42, 0x00, 0x00, 0x00] {
        rx.push(send(sio, tx));
        acks.push(ack(sio));
    }
    (rx, acks)
}

#[test]
fn cpu_deadlines_include_the_byte_and_both_ack_edges() {
    let mut sio = port(0);
    assert_eq!(sio.ticks_to_event(), u32::MAX);
    sio.write(0, 1, 0x01).unwrap();
    for interval in [BYTE, ACK_DELAY, ACK_LOW] {
        assert_eq!(sio.ticks_to_event(), interval);
        sio.advance(interval - 1).unwrap();
        assert_eq!(sio.ticks_to_event(), 1);
        sio.advance(1).unwrap();
    }
    assert_eq!(sio.ticks_to_event(), u32::MAX);
}

#[test]
fn status_fast_path_excludes_the_mid_byte_tx_ready_transition() {
    let mut sio = port(0);
    assert_eq!(sio.stable_status(), Some(status(&mut sio)));
    sio.write(0, 1, 0x01).unwrap();
    assert_eq!(sio.stable_status(), None);
    sio.advance(BYTE / 8 - 1).unwrap();
    assert_eq!(sio.stable_status(), None);
    sio.advance(1).unwrap();
    assert_eq!(sio.stable_status(), Some(status(&mut sio)));
    assert_ne!(sio.stable_status().unwrap() & 1, 0);
}

#[test]
fn a_digital_pad_answers_42h_with_its_id_and_active_low_switches() {
    let mut sio = port(0);
    sio.set_pad(0, Some(CROSS | START | L3));
    let (rx, acks) = poll(&mut sio);
    // L3 exists only in analog mode: the digital pad reports it released.
    assert_eq!(rx, [0xff, 0x41, 0x5a, 0xf7, 0xbf]);
    assert_eq!(acks, [true, true, true, true, false]);
    // A sixth byte gets the idle line and no /ACK.
    assert_eq!(send(&mut sio, 0), 0xff);
    assert!(!ack(&mut sio));
    // Releasing /CS restarts the exchange.
    sio.write(10, 2, 0x1001).unwrap();
    sio.write(10, 2, 0x1003).unwrap();
    sio.set_pad(0, Some(0));
    assert_eq!(poll(&mut sio).0, [0xff, 0x41, 0x5a, 0xff, 0xff]);
}

#[test]
fn an_empty_port_or_another_address_leaves_the_line_idle_without_ack() {
    let mut sio = port(1);
    assert_eq!(send(&mut sio, 0x01), 0xff);
    assert!(!ack(&mut sio));
    // An address no device answers leaves them silent until /CS rises.
    let mut sio = port(0);
    assert_eq!(send(&mut sio, 0x02), 0xff);
    assert!(!ack(&mut sio));
    assert_eq!(send(&mut sio, 0x42), 0xff);
    assert!(!ack(&mut sio));
    sio.write(10, 2, 0x1000).unwrap();
    sio.write(10, 2, 0x1003).unwrap();
    assert_eq!(send(&mut sio, 0x01), 0xff);
    assert!(ack(&mut sio));
    // Switching ports while selected also restarts both pads.
    sio.set_pad(1, Some(0));
    sio.write(10, 2, 0x3003).unwrap();
    assert_eq!(poll(&mut sio).0, [0xff, 0x41, 0x5a, 0xff, 0xff]);
    sio.set_pad(1, None);
    sio.write(10, 2, 0x1003).unwrap();
    sio.write(10, 2, 0x3003).unwrap();
    assert_eq!(send(&mut sio, 0x01), 0xff);
    assert!(!ack(&mut sio));
}

#[test]
fn transfer_flags_follow_the_byte_and_the_baud_rate() {
    let mut sio = port(0);
    assert_eq!(status(&mut sio), 0b101);
    sio.write(0, 1, 0x01).unwrap();
    // TX ready returns after the start bit, TX idle after the whole byte.
    assert_eq!(status(&mut sio), 0);
    sio.advance(0x88 - 1).unwrap();
    assert_eq!(status(&mut sio), 0);
    sio.advance(1).unwrap();
    assert_eq!(status(&mut sio), 0b001);
    // A byte written now waits; a second replaces it.
    sio.write(0, 1, 0x55).unwrap();
    sio.write(0, 1, 0x42).unwrap();
    assert_eq!(status(&mut sio), 0);
    sio.advance(BYTE - 0x88).unwrap();
    assert_eq!(status(&mut sio) & 0b110, 0b010);
    sio.advance(BYTE).unwrap();
    assert_eq!(status(&mut sio) & 0b111, 0b111);
    assert_eq!(sio.read(0, 1), Ok(0xff));
    assert_eq!(sio.read(0, 1), Ok(0x41));
    // MUL1 drops the low bit of an odd reload: 0x89 gives 0x88-clock bits.
    let mut sio = Sio0::new().unwrap();
    sio.write(8, 2, 0x0d).unwrap();
    sio.write(14, 2, 0x89).unwrap();
    sio.write(10, 2, 0x0001).unwrap();
    sio.write(0, 1, 0).unwrap();
    sio.advance(BYTE - 1).unwrap();
    assert_eq!(status(&mut sio) & 4, 0);
    sio.advance(1).unwrap();
    assert_eq!(status(&mut sio) & 4, 4);
    // MUL16: 0x89 * 16 clocks per bit.
    let mut sio = Sio0::new().unwrap();
    sio.write(8, 2, 0x0e).unwrap();
    sio.write(14, 2, 0x89).unwrap();
    sio.write(10, 2, 0x0001).unwrap();
    sio.write(0, 1, 0).unwrap();
    sio.advance(0x890 * 8 - 1).unwrap();
    assert_eq!(status(&mut sio) & 4, 0);
    sio.advance(1).unwrap();
    assert_eq!(status(&mut sio) & 4, 4);
    // Without /CS nothing is received unless RXEN forces one byte.
    assert_eq!(status(&mut sio) & 2, 0);
    sio.write(10, 2, 0x0005).unwrap();
    sio.write(0, 1, 0).unwrap();
    sio.advance(0x890 * 8).unwrap();
    assert_eq!(sio.read(0, 1), Ok(0xff));
    assert_eq!(sio.read(10, 2), Ok(0x0001));
}

#[test]
fn sr_bit_9_is_a_level_that_a_low_ack_sets_again() {
    let mut sio = port(0);
    send(&mut sio, 0x01);
    sio.advance(ACK_DELAY).unwrap();
    assert!(sio.take_irq_edge());
    // Acknowledged while /ACK is still low: bit 9 is set again at once.
    sio.write(10, 2, 0x1013).unwrap();
    assert_eq!(status(&mut sio) & 0x280, 0x280);
    sio.advance(ACK_LOW).unwrap();
    assert_eq!(status(&mut sio) & 0x280, 0x200);
    sio.write(10, 2, 0x1013).unwrap();
    assert_eq!(status(&mut sio) & 0x280, 0);
    // Without CR bit 12 /ACK shows in bit 7 only.
    sio.write(10, 2, 0x0003).unwrap();
    sio.take_irq_edge();
    send(&mut sio, 0x42);
    sio.advance(ACK_DELAY).unwrap();
    assert_eq!(status(&mut sio) & 0x280, 0x80);
    assert!(!sio.take_irq_edge());
}

#[test]
fn reset_refusals_and_register_reads() {
    let mut sio = port(0);
    assert_eq!(sio.read(8, 2), Ok(0x0d));
    assert_eq!(sio.read(10, 2), Ok(0x1003));
    assert_eq!(sio.read(14, 2), Ok(0x88));
    // Refused: wide DR reads, TX/RX interrupts, other
    // character formats, sending with TX disabled and unknown pad commands.
    assert_eq!(sio.read(0, 1), Ok(0));
    send(&mut sio, 0x01);
    assert_eq!(sio.read(0, 2), Err(Unsupported));
    assert_eq!(sio.write(10, 2, 0x1403), Err(Unsupported));
    assert_eq!(sio.write(10, 2, 0x0803), Err(Unsupported));
    assert_eq!(sio.write(12, 2, 0), Err(Unsupported));
    sio.write(0, 1, 0x50).unwrap();
    assert_eq!(sio.advance(BYTE), Err(Unsupported));
    let mut sio = port(0);
    sio.write(8, 2, 0x1d).unwrap();
    assert_eq!(sio.write(0, 1, 0x01), Err(Unsupported));
    let mut sio = port(0);
    sio.write(10, 2, 0x1002).unwrap();
    assert_eq!(sio.write(0, 1, 0x01), Err(Unsupported));
    // CR bit 6 resets everything but the baud rate and the pads.
    let mut sio = port(0);
    sio.set_pad(0, Some(CROSS));
    send(&mut sio, 0x01);
    sio.write(10, 2, 0x0040).unwrap();
    assert_eq!(
        (sio.read(8, 2), sio.read(10, 2), sio.read(14, 2)),
        (Ok(0), Ok(0), Ok(0x88))
    );
    assert_eq!(status(&mut sio), 0b101);
    assert!(sio.idle());
    sio.write(8, 2, 0x0d).unwrap();
    sio.write(10, 2, 0x1003).unwrap();
    assert_eq!(poll(&mut sio).0, [0xff, 0x41, 0x5a, 0xff, 0xbf]);
}
