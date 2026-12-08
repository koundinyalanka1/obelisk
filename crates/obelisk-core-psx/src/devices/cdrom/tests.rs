use super::*;

fn drive(tray: Tray) -> Cdrom {
    let mut cd = Cdrom::new(tray);
    select(&mut cd, 1);
    cd.write(2, 0x1f).unwrap();
    cd
}

fn select(cd: &mut Cdrom, index: u8) {
    cd.write(0, index).unwrap();
}

fn command(cd: &mut Cdrom, command: u8, params: &[u8]) {
    select(cd, 0);
    for &p in params {
        cd.write(2, p).unwrap();
    }
    cd.write(1, command).unwrap();
}

fn flags(cd: &mut Cdrom) -> u8 {
    select(cd, 1);
    cd.read(3).unwrap()
}

fn acknowledge(cd: &mut Cdrom, bits: u8) {
    select(cd, 1);
    cd.write(3, bits).unwrap();
}

/// Reads the bytes RSLRRDY reports.
fn response(cd: &mut Cdrom) -> Vec<u8> {
    let mut bytes = Vec::new();
    while cd.read(0).unwrap() & 0x20 != 0 {
        bytes.push(cd.read(1).unwrap());
    }
    bytes
}

/// Sends a command and returns its first interrupt and response, checking
/// the interrupt arrives exactly `ticks` after the command.
fn exchange(cd: &mut Cdrom, op: u8, params: &[u8], ticks: u32) -> (u8, Vec<u8>) {
    command(cd, op, params);
    assert_eq!(cd.read(0).unwrap() & 0x80, 0x80, "busy after {op:#04x}");
    cd.advance(ticks - 1).unwrap();
    assert_eq!(flags(cd) & 7, 0);
    assert!(!cd.take_irq_edge());
    cd.advance(1).unwrap();
    assert!(cd.take_irq_edge());
    assert_eq!(cd.read(0).unwrap() & 0x80, 0);
    let int = flags(cd) & 7;
    (int, response(cd))
}

#[test]
fn power_on_registers_read_as_psx_spx_lists() {
    let mut cd = Cdrom::new(Tray::Open);
    // Bank 0, parameter FIFO empty and not full, nothing else.
    assert_eq!(cd.read(0), Ok(0x18));
    assert_eq!(cd.read(3), Ok(0xe0));
    select(&mut cd, 1);
    assert_eq!(cd.read(0), Ok(0x19));
    assert_eq!(cd.read(3), Ok(0xe0));
    cd.write(2, 0xff).unwrap();
    select(&mut cd, 2);
    assert_eq!(cd.read(3), Ok(0xff));
    assert!(!cd.take_irq_edge());
    assert!(cd.idle());
}

#[test]
fn getstat_reports_the_open_lid_and_the_response_repeats_after_16_bytes() {
    let mut cd = drive(Tray::Open);
    assert_eq!(exchange(&mut cd, 0x01, &[], ACK_STOPPED), (3, vec![0x10]));
    assert_eq!(flags(&mut cd), 0xe3);
    // Past the response: zeros to 16 bytes, then the response again.
    let rest: Vec<u8> = (0..16).map(|_| cd.read(1).unwrap()).collect();
    assert_eq!(rest[..15], [0; 15]);
    assert_eq!(rest[15], 0x10);
    assert_eq!(cd.read(0).unwrap() & 0x20, 0);
    acknowledge(&mut cd, 0x07);
    assert_eq!(flags(&mut cd), 0xe0);
    // The lid stays open, so the shell bit stays set.
    assert_eq!(exchange(&mut cd, 0x01, &[], ACK_STOPPED), (3, vec![0x10]));
}

#[test]
fn an_empty_closed_tray_reports_no_disc_after_getid() {
    let mut cd = drive(Tray::Empty);
    assert_eq!(exchange(&mut cd, 0x01, &[], ACK_STOPPED), (3, vec![0]));
    acknowledge(&mut cd, 0x1f);
    assert_eq!(exchange(&mut cd, 0x1a, &[], ACK_STOPPED), (3, vec![0]));
    // The second response waits for the first to be acknowledged.
    cd.advance(SECOND_GETID * 2).unwrap();
    assert_eq!(flags(&mut cd) & 7, 3);
    assert!(!cd.take_irq_edge());
    acknowledge(&mut cd, 0x07);
    cd.advance(1).unwrap();
    assert!(cd.take_irq_edge());
    assert_eq!(flags(&mut cd) & 7, 5);
    assert_eq!(response(&mut cd), [0x08, 0x40, 0, 0, 0, 0, 0, 0]);
    acknowledge(&mut cd, 0x07);
    assert!(cd.idle());
    // Test 21h: the door switch reads closed.
    assert_eq!(
        exchange(&mut cd, 0x19, &[0x21], ACK_STOPPED),
        (3, vec![0x00])
    );
}

#[test]
fn the_second_getid_response_comes_after_its_delay() {
    let mut cd = drive(Tray::Empty);
    exchange(&mut cd, 0x1a, &[], ACK_STOPPED);
    acknowledge(&mut cd, 0x07);
    cd.advance(SECOND_GETID - 1).unwrap();
    assert_eq!(flags(&mut cd) & 7, 0);
    cd.advance(1).unwrap();
    assert!(cd.take_irq_edge());
    assert_eq!(flags(&mut cd) & 7, 5);
}

#[test]
fn an_open_lid_refuses_getid_and_disc_commands_with_80h() {
    let mut cd = drive(Tray::Open);
    assert_eq!(
        exchange(&mut cd, 0x1a, &[], ACK_STOPPED),
        (5, vec![0x11, 0x80])
    );
    acknowledge(&mut cd, 0x1f);
    assert!(cd.idle());
    for (op, params) in [
        (0x02u8, &[0u8, 2, 0][..]),
        (0x03, &[]),
        (0x03, &[1]),
        (0x06, &[]),
        (0x08, &[]),
        (0x09, &[]),
        (0x0c, &[]),
        (0x0d, &[1, 1]),
        (0x14, &[1]),
        (0x15, &[]),
        (0x1b, &[]),
    ] {
        assert_eq!(
            exchange(&mut cd, op, params, ACK_STOPPED),
            (5, vec![0x11, 0x80]),
            "{op:#04x}"
        );
        acknowledge(&mut cd, 0x1f);
    }
}

#[test]
fn invalid_commands_and_parameter_counts_answer_int5() {
    let mut cd = drive(Tray::Empty);
    for (op, params, code) in [
        (0x00u8, &[][..], 0x40u8),
        (0x17, &[], 0x40),
        (0x20, &[], 0x40),
        (0x60, &[], 0x40),
        (0xff, &[], 0x40),
        (0x01, &[0], 0x20),
        (0x02, &[0], 0x20),
        (0x03, &[1, 2], 0x20),
        (0x0e, &[], 0x20),
        (0x1a, &[0], 0x20),
    ] {
        assert_eq!(
            exchange(&mut cd, op, params, ACK_STOPPED),
            (5, vec![0x01, code]),
            "{op:#04x}"
        );
        // Every parameter was consumed.
        assert_eq!(cd.read(0).unwrap() & 0x18, 0x18);
        acknowledge(&mut cd, 0x1f);
    }
}

#[test]
fn test_20h_reports_the_pu18_controller_and_setmode_and_init_answer() {
    let mut cd = drive(Tray::Open);
    assert_eq!(
        exchange(&mut cd, 0x19, &[0x20], ACK_STOPPED),
        (3, vec![0x97, 0x01, 0x10, 0xc2])
    );
    acknowledge(&mut cd, 0x07);
    assert_eq!(
        exchange(&mut cd, 0x0e, &[0x80], ACK_STOPPED),
        (3, vec![0x10])
    );
    assert_eq!(cd.mode, 0x80);
    acknowledge(&mut cd, 0x07);
    assert_eq!(exchange(&mut cd, 0x0a, &[], ACK_INIT), (3, vec![0x10]));
    assert_eq!(cd.mode, 0x20);
    acknowledge(&mut cd, 0x07);
    cd.advance(SECOND_INIT - 1).unwrap();
    assert_eq!(flags(&mut cd) & 7, 0);
    cd.advance(1).unwrap();
    assert_eq!(flags(&mut cd) & 7, 2);
    assert_eq!(response(&mut cd), [0x10]);
}

#[test]
fn acknowledging_the_interrupt_drains_unread_response_bytes() {
    let mut cd = drive(Tray::Open);
    command(&mut cd, 0x19, &[0x20]);
    cd.advance(ACK_STOPPED).unwrap();
    assert_eq!(cd.read(1), Ok(0x97));
    // BFEMPT/BFWRDY acknowledgements leave the response alone.
    acknowledge(&mut cd, 0x18);
    assert_eq!(cd.read(1), Ok(0x01));
    acknowledge(&mut cd, 0x07);
    assert_eq!(cd.read(0).unwrap() & 0x20, 0);
    assert_eq!(cd.read(1), Ok(0));
}

#[test]
fn a_command_waits_for_the_previous_interrupt_to_be_acknowledged() {
    let mut cd = drive(Tray::Open);
    exchange(&mut cd, 0x01, &[], ACK_STOPPED);
    command(&mut cd, 0x19, &[0x20]);
    cd.advance(ACK_STOPPED * 4).unwrap();
    // Still busy and still holding the Getstat interrupt.
    assert_eq!(cd.read(0).unwrap() & 0x80, 0x80);
    assert_eq!(flags(&mut cd) & 7, 3);
    acknowledge(&mut cd, 0x07);
    assert!(!cd.take_irq_edge());
    cd.advance(1).unwrap();
    assert!(cd.take_irq_edge());
    assert_eq!(response(&mut cd), [0x97, 0x01, 0x10, 0xc2]);
}

#[test]
fn the_interrupt_line_follows_enable_and_flags() {
    let mut cd = Cdrom::new(Tray::Open);
    command(&mut cd, 0x01, &[]);
    cd.advance(ACK_STOPPED).unwrap();
    // Flagged but masked: no edge until enabled.
    assert_eq!(flags(&mut cd), 0xe3);
    assert!(!cd.take_irq_edge());
    cd.write(2, 0x04).unwrap();
    assert!(!cd.take_irq_edge());
    cd.write(2, 0x02).unwrap();
    assert!(cd.take_irq_edge());
    // Acknowledging one INT bit leaves a nonzero type and the line high.
    cd.write(3, 0x01).unwrap();
    assert_eq!(cd.read(3), Ok(0xe2));
    cd.write(3, 0x02).unwrap();
    assert_eq!(cd.read(3), Ok(0xe0));
    cd.write(2, 0x1f).unwrap();
    assert!(!cd.take_irq_edge());
}

#[test]
fn parameter_clear_refusals_volumes_and_reset() {
    let mut cd = drive(Tray::Open);
    select(&mut cd, 0);
    for i in 0..16 {
        cd.write(2, i).unwrap();
    }
    assert_eq!(cd.read(0).unwrap() & 0x18, 0);
    assert_eq!(cd.write(2, 16), Err(Unsupported));
    acknowledge(&mut cd, 0x40);
    select(&mut cd, 0);
    assert_eq!(cd.read(0).unwrap() & 0x18, 0x18);
    // No sector data, sound-map uploads or decoder reset.
    assert_eq!(cd.read(2), Err(Unsupported));
    assert_eq!(cd.write(3, 0x40), Err(Unsupported));
    cd.write(3, 0x80).unwrap();
    select(&mut cd, 1);
    assert_eq!(cd.write(1, 0), Err(Unsupported));
    assert_eq!(cd.write(3, 0x80), Err(Unsupported));
    // Undocumented empty-tray answers are refused, not invented.
    command(&mut cd, 0x1e, &[]);
    assert_eq!(cd.advance(ACK_STOPPED), Err(Unsupported));
    command(&mut cd, 0x01, &[]);
    assert_eq!(cd.write(1, 0x01), Err(Unsupported));
    // Volumes apply when ADPCTL bit 5 is written.
    select(&mut cd, 2);
    cd.write(2, 0x40).unwrap();
    cd.write(3, 0x11).unwrap();
    select(&mut cd, 3);
    cd.write(1, 0x22).unwrap();
    cd.write(2, 0x33).unwrap();
    assert_eq!(cd.applied_volume, [0x80, 0, 0x80, 0]);
    cd.write(3, 0x21).unwrap();
    assert_eq!(cd.applied_volume, [0x40, 0x11, 0x22, 0x33]);
    assert_eq!(cd.adpctl, 1);
    cd.reset();
    assert_eq!((cd.read(0), cd.tray()), (Ok(0x18), Tray::Open));
    assert!(cd.idle());
    assert_eq!(cd.applied_volume, [0x80, 0, 0x80, 0]);
}

#[test]
fn init_issued_again_before_int2_is_dropped() {
    let mut cd = drive(Tray::Empty);
    exchange(&mut cd, 0x0a, &[], ACK_INIT);
    acknowledge(&mut cd, 7);
    command(&mut cd, 0x0a, &[]);
    assert!(!cd.busy());
    cd.advance(SECOND_INIT).unwrap();
    assert_eq!(flags(&mut cd) & 7, INT_COMPLETE);
    acknowledge(&mut cd, 7);
    assert!(cd.idle());
}

#[test]
fn raw_sector_fifo_is_stable_across_subsequent_drive_reads() {
    let mut cd = drive(Tray::Empty);
    cd.mount(
        DiscToc::from_timeline(&[0, 750], 0, 800).unwrap(),
        Some(Region::NorthAmerica),
    );
    assert_eq!(
        exchange(&mut cd, 0x14, &[2], ACK_STOPPED),
        (3, vec![2, 0, 0x12])
    );
    acknowledge(&mut cd, 7);
    assert_eq!(exchange(&mut cd, 0x0e, &[0xa0], ACK_STOPPED), (3, vec![2]));
    acknowledge(&mut cd, 7);
    exchange(&mut cd, 0x06, &[], ACK_STOPPED);
    acknowledge(&mut cd, 7);
    cd.advance(disc::SECTOR_TICKS / 2).unwrap();
    assert_eq!(cd.sector_request(), Some(0));
    let raw = std::array::from_fn(|i| i as u8);
    cd.supply(&raw, Some(SectorFormat::Mode2));
    assert_eq!(flags(&mut cd) & 7, 1);
    acknowledge(&mut cd, 7);
    select(&mut cd, 0);
    cd.write(3, 0x80).unwrap();
    assert_eq!(cd.available(), 2340);
    assert_eq!(cd.read(2), Ok(12));
    cd.advance(disc::SECTOR_TICKS / 2).unwrap();
    assert_eq!(cd.sector_request(), Some(1));
    cd.supply(&[0xab; 2352], Some(SectorFormat::Mode1));
    assert_eq!(cd.read(2), Ok(13));
    cd.write(3, 0).unwrap();
    cd.write(3, 0x80).unwrap();
    assert_eq!(cd.read(2), Ok(0xab));
    cd.reset();
    assert_eq!(cd.available(), 0);
    assert_eq!(cd.stat(), 2);
}

#[test]
fn cdda_plays_sectors_with_volume_routing_and_pauses_at_the_next_track() {
    let mut cd = drive(Tray::Empty);
    cd.mount(
        DiscToc::from_timeline(&[0, 10, 12], 0, 14).unwrap(),
        Some(Region::NorthAmerica),
    );
    exchange(&mut cd, 0x0e, &[0x02], ACK_STOPPED);
    acknowledge(&mut cd, 7);
    assert_eq!(exchange(&mut cd, 3, &[2], ACK_STOPPED), (3, vec![2]));
    acknowledge(&mut cd, 7);
    cd.advance(disc::SECTOR_TICKS).unwrap();
    let mut audio = [0; 2352];
    for frame in audio.as_chunks_mut::<4>().0 {
        frame.copy_from_slice(&[0x34, 0x12, 0xfe, 0xff]);
    }
    assert_eq!(cd.sector_request(), Some(10));
    cd.supply(&audio, Some(SectorFormat::Audio));
    assert_eq!(cd.audio_sample(), [0x1234, -2]);
    assert_eq!(
        exchange(&mut cd, 0x10, &[], ACK_STOPPED),
        (5, vec![0x83, 0x80])
    );
    acknowledge(&mut cd, 7);
    // Route left to right, right to left. The new matrix applies on ADPCTL.
    select(&mut cd, 2);
    cd.write(2, 0).unwrap();
    cd.write(3, 0x80).unwrap();
    select(&mut cd, 3);
    cd.write(1, 0).unwrap();
    cd.write(2, 0x80).unwrap();
    assert_eq!(cd.audio_sample(), [0x1234, -2]);
    cd.write(3, 0x20).unwrap();
    for _ in 2..588 {
        assert_eq!(cd.audio_sample(), [-2, 0x1234]);
    }
    assert_eq!(cd.audio_sample(), [0, 0]);
    cd.advance(disc::SECTOR_TICKS).unwrap();
    assert_eq!(cd.sector_request(), Some(11));
    cd.supply(&audio, Some(SectorFormat::Audio));
    assert_eq!(flags(&mut cd) & 7, 0);
    cd.advance(disc::SECTOR_TICKS).unwrap();
    assert_eq!(flags(&mut cd) & 7, 4);
    assert_eq!(response(&mut cd), vec![2]);
    assert_eq!(cd.sector_request(), None);
    assert_eq!(cd.audio_sample(), [0, 0]);
}

#[test]
fn missing_sector_raises_a_drive_error_and_cannot_rearm_the_old_sector() {
    let mut cd = drive(Tray::Empty);
    cd.mount(
        DiscToc::from_timeline(&[0], 0, 1).unwrap(),
        Some(Region::NorthAmerica),
    );
    exchange(&mut cd, 0x06, &[], ACK_STOPPED);
    acknowledge(&mut cd, 7);
    cd.advance(disc::SECTOR_TICKS).unwrap();
    cd.supply(&[0x55; 2352], Some(SectorFormat::Mode1));
    acknowledge(&mut cd, 7);
    cd.advance(disc::SECTOR_TICKS).unwrap();
    assert_eq!(cd.sector_request(), Some(1));
    cd.supply(&[0; 2352], None);
    assert_eq!(flags(&mut cd) & 7, INT_ERROR);
    assert_eq!(response(&mut cd), [3, 4]);
    acknowledge(&mut cd, 7);
    select(&mut cd, 0);
    cd.write(3, 0x80).unwrap();
    assert_eq!(cd.available(), 0);
    assert_eq!(cd.sector_request(), None);
}
