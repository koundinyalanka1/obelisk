use super::*;
use crate::devices::sio::Sio0;

const ACK: Option<u32> = Some(ACK_DELAY);
const CROSS: u16 = 1 << 14;
const L3: u16 = 1 << 1;
const R3: u16 = 1 << 2;
const STICKS: [u8; 4] = [0x00, 0x40, 0xc0, 0xff];
const DUALSHOCK: Controller = Controller::DualShock { analog: false };

/// Sends `bytes` after /CS falls and returns each reply; `None` where the
/// controller was silent.
fn transact(pad: &mut Pad, bytes: &[u8]) -> Vec<Reply> {
    pad.release();
    bytes.iter().map(|&tx| pad.exchange(tx).unwrap()).collect()
}

/// A whole command: address, `command`, the `5Ah` slot and `params`,
/// padded with zeros to `length` bytes. Returns the replies after the
/// address, checking /ACK after every byte but the last.
fn command(pad: &mut Pad, command: u8, params: &[u8], length: usize) -> Vec<u8> {
    let mut tx = vec![0x01, command, 0];
    tx.extend_from_slice(params);
    tx.resize(length, 0);
    let r = transact(pad, &tx);
    for (i, reply) in r.iter().enumerate() {
        let delay = if i + 1 == length { None } else { ACK };
        assert_eq!(reply.unwrap().1, delay, "command {command:02x} byte {i}");
    }
    // Done: silent until /CS rises.
    assert_eq!(pad.exchange(0).unwrap(), None);
    r[1..].iter().map(|r| r.unwrap().0).collect()
}

/// A DualShock in config mode, switched to `analog` and back out.
fn configured(analog: bool) -> Pad {
    let mut pad = Pad::new(DUALSHOCK);
    command(&mut pad, CONFIG, &[1], 5);
    command(&mut pad, SET_MODE, &[u8::from(analog), 2], 9);
    command(&mut pad, CONFIG, &[0], 9);
    pad
}

#[test]
fn a_dualshock_powers_on_digital_and_reads_like_a_digital_pad() {
    for model in [Controller::Digital, DUALSHOCK] {
        let mut pad = Pad::new(model);
        pad.set_input(CROSS | L3 | R3, STICKS);
        // L3 and R3 are reported released, and there are no stick bytes.
        assert_eq!(command(&mut pad, READ, &[], 5), [0x41, 0x5a, 0xff, 0xbf]);
        assert_eq!(pad.rumble(), Rumble::default());
    }
    // Starting in analog mode, as with the Analog button pressed.
    let mut pad = Pad::new(Controller::DualShock { analog: true });
    pad.set_input(CROSS | L3, STICKS);
    assert_eq!(
        command(&mut pad, READ, &[], 9),
        [0x73, 0x5a, 0xfd, 0xbf, 0x00, 0x40, 0xc0, 0xff]
    );
}

#[test]
fn config_mode_selects_analog_mode_and_43h_reads_buttons_outside_it() {
    let mut pad = Pad::new(DUALSHOCK);
    pad.set_input(CROSS, STICKS);
    // In normal mode 43h answers as 42h, then enters config mode.
    assert_eq!(command(&mut pad, CONFIG, &[1], 5), [0x41, 0x5a, 0xff, 0xbf]);
    // Config mode: ID F3h, nine bytes, and 42h is forced analog.
    assert_eq!(
        command(&mut pad, READ, &[], 9),
        [0xf3, 0x5a, 0xff, 0xbf, 0x00, 0x40, 0xc0, 0xff]
    );
    assert_eq!(
        command(&mut pad, CONFIG, &[1], 9),
        [0xf3, 0x5a, 0, 0, 0, 0, 0, 0]
    );
    // LED values above 01h are ignored.
    command(&mut pad, SET_MODE, &[2, 3], 9);
    assert_eq!(command(&mut pad, 0x45, &[], 9)[4], 0);
    assert_eq!(
        command(&mut pad, SET_MODE, &[1, 3], 9),
        [0xf3, 0x5a, 0, 0, 0, 0, 0, 0]
    );
    command(&mut pad, CONFIG, &[0], 9);
    pad.set_input(CROSS | L3 | R3, STICKS);
    assert_eq!(
        command(&mut pad, READ, &[], 9),
        [0x73, 0x5a, 0xf9, 0xbf, 0x00, 0x40, 0xc0, 0xff]
    );
    // In analog mode 43h answers as an analog read.
    assert_eq!(command(&mut pad, CONFIG, &[0], 9)[..2], [0x73, 0x5a]);
    // And back to digital.
    let mut pad = configured(false);
    assert_eq!(command(&mut pad, READ, &[], 5), [0x41, 0x5a, 0xff, 0xff]);
}

#[test]
fn config_queries_answer_the_psx_spx_tables() {
    let mut pad = Pad::new(DUALSHOCK);
    command(&mut pad, CONFIG, &[1], 5);
    let query = |pad: &mut Pad, cmd: u8, ii: u8| command(pad, cmd, &[ii], 9)[2..].to_vec();
    assert_eq!(
        query(&mut pad, 0x45, 0),
        [0x01, 0x02, 0x00, 0x02, 0x01, 0x00]
    );
    command(&mut pad, SET_MODE, &[1, 0], 9);
    assert_eq!(
        query(&mut pad, 0x45, 0),
        [0x01, 0x02, 0x01, 0x02, 0x01, 0x00]
    );
    assert_eq!(
        query(&mut pad, 0x46, 0),
        [0x00, 0x00, 0x01, 0x02, 0x00, 0x0a]
    );
    assert_eq!(
        query(&mut pad, 0x46, 1),
        [0x00, 0x00, 0x01, 0x01, 0x01, 0x14]
    );
    assert_eq!(query(&mut pad, 0x46, 2), [0; 6]);
    assert_eq!(
        query(&mut pad, 0x47, 0),
        [0x00, 0x00, 0x02, 0x00, 0x01, 0x00]
    );
    assert_eq!(query(&mut pad, 0x48, 0), [0, 0, 0, 0, 0x01, 0]);
    assert_eq!(query(&mut pad, 0x48, 1), [0, 0, 0, 0, 0x01, 0]);
    assert_eq!(query(&mut pad, 0x48, 2), [0; 6]);
    assert_eq!(query(&mut pad, 0x4c, 0), [0, 0, 0, 0x04, 0, 0]);
    assert_eq!(query(&mut pad, 0x4c, 1), [0, 0, 0, 0x07, 0, 0]);
    assert_eq!(query(&mut pad, 0x4c, 2), [0; 6]);
    for unused in [0x40, 0x41, 0x49, 0x4a, 0x4b, 0x4e, 0x4f] {
        assert_eq!(query(&mut pad, unused, 0), [0; 6], "{unused:02x}");
    }
    // 4Dh returns the old motor map as it receives the new one.
    let map = [0x00, 0x01, 0xff, 0xff, 0xff, 0xff];
    assert_eq!(command(&mut pad, 0x4d, &map, 9)[2..], [0xff; 6]);
    assert_eq!(command(&mut pad, 0x4d, &map, 9)[2..], map);
}

#[test]
fn motors_follow_the_42h_bytes_through_the_map() {
    // Without a map, the one-motor method runs the small motor.
    let mut pad = configured(true);
    let small = Rumble {
        small: true,
        large: 0,
    };
    for (xx, yy, on) in [
        (0x40, 1, true),
        (0x7f, 0xff, true),
        (0x80, 1, false),
        (0x40, 0, false),
    ] {
        command(&mut pad, READ, &[xx, yy], 9);
        assert_eq!(pad.rumble().small, on, "{xx:02x} {yy:02x}");
    }
    command(&mut pad, READ, &[0, 0], 9);
    assert_eq!(pad.rumble(), Rumble::default());
    // Map byte 0 to the small motor and byte 1 to the large one.
    command(&mut pad, CONFIG, &[1], 9);
    command(&mut pad, 0x4d, &[0x00, 0x01, 0xff, 0xff, 0xff, 0xff], 9);
    command(&mut pad, CONFIG, &[0], 9);
    command(&mut pad, READ, &[0x01, 0x80], 9);
    assert_eq!(
        pad.rumble(),
        Rumble {
            small: true,
            large: 0x80
        }
    );
    command(&mut pad, READ, &[0xfe, 0xff], 9);
    assert_eq!(
        pad.rumble(),
        Rumble {
            small: false,
            large: 0xff
        }
    );
    // A map that skips byte 0 reads the large motor from a later byte.
    command(&mut pad, CONFIG, &[1], 9);
    command(&mut pad, 0x4d, &[0xff, 0xff, 0x01, 0x00, 0xff, 0xff], 9);
    command(&mut pad, CONFIG, &[0], 9);
    command(&mut pad, READ, &[0xff, 0xff, 0x20, 0x01], 9);
    assert_eq!(
        pad.rumble(),
        Rumble {
            small: true,
            large: 0x20
        }
    );
    // A digital read carries only two bytes, so the large motor stops.
    command(&mut pad, CONFIG, &[1], 9);
    command(&mut pad, SET_MODE, &[0, 0], 9);
    command(&mut pad, CONFIG, &[0], 9);
    command(&mut pad, READ, &[0x01, 0xff], 5);
    assert_eq!(pad.rumble(), Rumble::default());
    // The old method works in digital mode too; a digital pad has no motor.
    let mut pad = Pad::new(DUALSHOCK);
    command(&mut pad, READ, &[0x40, 0x01], 5);
    assert_eq!(pad.rumble(), small);
    let mut pad = Pad::new(Controller::Digital);
    command(&mut pad, READ, &[0x40, 0x01], 5);
    assert_eq!(pad.rumble(), Rumble::default());
}

#[test]
fn refusals() {
    let refused = |model: Controller, setup: &[(u8, u8, usize)], tx: &[u8]| {
        let mut pad = Pad::new(model);
        for &(cmd, p0, length) in setup {
            command(&mut pad, cmd, &[p0], length);
        }
        pad.release();
        let (last, head) = tx.split_last().unwrap();
        for &byte in head {
            pad.exchange(byte).unwrap();
        }
        pad.exchange(*last)
    };
    // A digital pad knows only 42h.
    let mut pad = Pad::new(Controller::Digital);
    assert_eq!(
        transact(&mut pad, &[1, CONFIG, 0]),
        [Some((0xff, ACK)), Some((0x41, None)), None]
    );
    assert_eq!(command(&mut pad, READ, &[], 5), [0x41, 0x5a, 0xff, 0xff]);
    // Outside config mode a DualShock knows 42h and 43h.
    assert_eq!(refused(DUALSHOCK, &[], &[0x01, 0x44]), Err(Unsupported));
    assert_eq!(refused(DUALSHOCK, &[], &[0x01, 0x4d]), Err(Unsupported));
    // Config mode takes 40h-4Fh.
    let config = [(CONFIG, 1, 5)];
    assert_eq!(refused(DUALSHOCK, &config, &[0x01, 0x50]), Err(Unsupported));
    assert_eq!(refused(DUALSHOCK, &config, &[0x01, 0x3f]), Err(Unsupported));
    // 43h with anything but 00h or 01h, at the end of the command.
    assert_eq!(
        refused(DUALSHOCK, &[], &[0x01, 0x43, 0, 2, 0]),
        Err(Unsupported)
    );
    assert_eq!(
        refused(DUALSHOCK, &config, &[0x01, 0x43, 0, 0xff, 0, 0, 0, 0, 0]),
        Err(Unsupported)
    );
}

#[test]
fn through_sio0_a_dualshock_keeps_its_mode_until_another_model_is_plugged_in() {
    let mut sio = Sio0::new().unwrap();
    sio.set_controller(1, Some(DUALSHOCK));
    let pad = |sio: &mut Sio0| *sio.pads[1].as_mut().unwrap();
    let mut configured = configured(true);
    sio.pads[1] = Some(configured);
    sio.set_input(1, CROSS, STICKS);
    // The same model plugged in again keeps its mode and input; a reset of
    // the port keeps the controller too.
    sio.set_controller(1, Some(Controller::DualShock { analog: false }));
    sio.reset();
    let mut kept = pad(&mut sio);
    assert_eq!(
        command(&mut kept, READ, &[0x40, 1], 9),
        [0x73, 0x5a, 0xff, 0xbf, 0x00, 0x40, 0xc0, 0xff]
    );
    command(&mut configured, READ, &[0x40, 1], 9);
    assert_eq!(kept.rumble(), configured.rumble());
    sio.pads[1] = Some(kept);
    assert!(sio.rumble(1).small);
    // Another model starts at its power-on state.
    sio.set_controller(1, Some(Controller::Digital));
    assert_eq!(sio.rumble(1), Rumble::default());
    let mut digital = pad(&mut sio);
    assert_eq!(
        command(&mut digital, READ, &[], 5),
        [0x41, 0x5a, 0xff, 0xff]
    );
    sio.set_controller(1, Some(Controller::DualShock { analog: true }));
    let mut analog = pad(&mut sio);
    assert_eq!(command(&mut analog, READ, &[], 9)[0], 0x73);
    sio.set_controller(1, None);
    assert_eq!(sio.rumble(1), Rumble::default());
    // `set_pad` is a digital pad with centered sticks.
    sio.set_controller(0, Some(DUALSHOCK));
    sio.set_pad(0, Some(CROSS));
    assert!(pad_is_digital(&mut sio));
}

fn pad_is_digital(sio: &mut Sio0) -> bool {
    sio.pads[0].unwrap().is(Controller::Digital)
}
