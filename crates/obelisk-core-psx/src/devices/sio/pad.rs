//! Controllers on SIO0, address `01h`: the digital pad (SCPH-1080) and the
//! DualShock (SCPH-1200).
//!
//! Replies, config mode and motors follow psx-spx
//! (<https://psx-spx.consoledev.net/controllersandmemorycards/>). What it
//! leaves open is refused.

use super::{ACK_DELAY, Reply, Unsupported};

#[cfg(test)]
mod tests;

/// A controller model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Controller {
    /// SCPH-1080: switches only.
    Digital,
    /// SCPH-1200. `analog` starts it in analog mode, as if its Analog button
    /// had been pressed before the game ran; the console powers it on
    /// digital.
    DualShock { analog: bool },
}

/// What a DualShock's motors are doing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rumble {
    /// The small motor, on or off.
    pub small: bool,
    /// The large motor's speed, 0 stopped to 255 fastest.
    pub large: u8,
}

/// Stick bytes at rest: right X, right Y, left X, left Y.
pub const STICKS_CENTERED: [u8; 4] = [0x80; 4];

/// L3 and R3 report only in analog and config mode.
const STICK_BUTTONS: u16 = 0b110;

const READ: u8 = 0x42;
const CONFIG: u8 = 0x43;
const SET_MODE: u8 = 0x44;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Pad {
    model: Controller,
    /// Pressed buttons in the PS1 switch layout, active high.
    buttons: u16,
    sticks: [u8; 4],
    /// Analog mode, LED red.
    analog: bool,
    config: bool,
    /// Bytes exchanged since /CS fell; `None` while the pad is silent.
    step: Option<u8>,
    command: u8,
    /// Bytes in the current transfer: 5 digital, 9 analog or config.
    length: u8,
    /// The bytes received after `5Ah`.
    params: [u8; 6],
    /// Command `4Dh`'s map from `42h` parameter bytes to motors.
    motor_map: [u8; 6],
    rumble: Rumble,
}

impl Pad {
    /// A controller at power-on.
    pub(crate) fn new(model: Controller) -> Self {
        Self {
            model,
            buttons: 0,
            sticks: STICKS_CENTERED,
            analog: model == Controller::DualShock { analog: true },
            config: false,
            step: Some(0),
            command: 0,
            length: 0,
            params: [0; 6],
            motor_map: [0xff; 6],
            rumble: Rumble::default(),
        }
    }

    pub(crate) fn is(&self, model: Controller) -> bool {
        core::mem::discriminant(&self.model) == core::mem::discriminant(&model)
    }

    pub(crate) fn set_input(&mut self, buttons: u16, sticks: [u8; 4]) {
        self.buttons = buttons;
        self.sticks = sticks;
    }

    pub(crate) fn analog(&self) -> bool {
        self.analog
    }
    pub(crate) fn config(&self) -> bool {
        self.config
    }
    pub(crate) fn rumble(&self) -> Rumble {
        self.rumble
    }

    /// /CS rose: the next byte is an address again.
    pub(crate) fn release(&mut self) {
        self.step = Some(0);
    }

    /// Plugged in while /CS is low: silent until it rises.
    pub(crate) fn mute(&mut self) {
        self.step = None;
    }

    /// The reply to parameter byte `index` (0 is the byte after `5Ah`).
    fn data(&self, index: usize) -> u8 {
        let ii = self.params[0];
        if !self.config || self.command == READ {
            let report = if self.config || self.analog {
                self.buttons
            } else {
                self.buttons & !STICK_BUTTONS
            };
            let switches = !report;
            let [s0, s1, s2, s3] = self.sticks;
            return [switches as u8, (switches >> 8) as u8, s0, s1, s2, s3][index];
        }
        let table = match self.command {
            0x45 => [0x01, 0x02, u8::from(self.analog), 0x02, 0x01, 0x00],
            0x46 if ii == 0 => [0, 0, 0x01, 0x02, 0x00, 0x0a],
            0x46 if ii == 1 => [0, 0, 0x01, 0x01, 0x01, 0x14],
            0x47 => [0, 0, 0x02, 0, 0x01, 0],
            0x48 => [0, 0, 0, 0, u8::from(ii <= 1), 0],
            0x4c if ii == 0 => [0, 0, 0, 0x04, 0, 0],
            0x4c if ii == 1 => [0, 0, 0, 0x07, 0, 0],
            // The old map, before this command stores the new one.
            0x4d => self.motor_map,
            // 43h, 44h (whose error byte is 00h) and the unused commands.
            _ => [0; 6],
        };
        table[index]
    }

    /// The controller's answer to `tx`; `None` while it is silent.
    pub(crate) fn exchange(&mut self, tx: u8) -> Result<Reply, Unsupported> {
        let Some(step) = self.step else {
            return Ok(None);
        };
        let reply = match step {
            // Hi-Z while the controller decodes its address.
            0 if tx == 0x01 => 0xff,
            // The ID is already shifting out as the command arrives.
            // A digital pad ends the DualShock configuration probe here.
            1 if self.model == Controller::Digital && tx == CONFIG => {
                self.step = None;
                return Ok(Some((0x41, None)));
            }
            1 => self.start(tx)?,
            2 => 0x5a,
            s if s > 2 && s < self.length => {
                let index = usize::from(s - 3);
                let reply = self.data(index);
                self.params[index] = tx;
                if self.config && self.command == 0x4d {
                    self.motor_map[index] = tx;
                }
                reply
            }
            // Not addressed, or done: silent until /CS rises.
            _ => {
                self.step = None;
                return Ok(None);
            }
        };
        self.step = Some(step + 1);
        // /ACK follows every byte but the last, which ends the command.
        if step + 1 == self.length {
            self.finish()?;
            return Ok(Some((reply, None)));
        }
        Ok(Some((reply, Some(ACK_DELAY))))
    }

    /// Takes the command byte and answers with the ID.
    fn start(&mut self, tx: u8) -> Result<u8, Unsupported> {
        let dualshock = self.model != Controller::Digital;
        let id = if self.config {
            if !(0x40..=0x4f).contains(&tx) {
                return Err(Unsupported);
            }
            0xf3
        } else if tx == READ || (dualshock && tx == CONFIG) {
            if self.analog { 0x73 } else { 0x41 }
        } else {
            return Err(Unsupported);
        };
        self.command = tx;
        self.length = if self.config || self.analog { 9 } else { 5 };
        self.params = [0; 6];
        Ok(id)
    }

    fn finish(&mut self) -> Result<(), Unsupported> {
        let p0 = self.params[0];
        match (self.config, self.command) {
            (_, READ) => self.drive_motors(),
            (_, CONFIG) => {
                self.config = match p0 {
                    0 => false,
                    1 => true,
                    _ => return Err(Unsupported),
                }
            }
            // LED values above 01h are ignored. The lock byte only governs
            // the Analog button, which is not modeled.
            (true, SET_MODE) if p0 <= 1 => self.analog = p0 == 1,
            _ => {}
        }
        Ok(())
    }

    fn drive_motors(&mut self) {
        if self.model == Controller::Digital {
            return;
        }
        let [xx, yy, ..] = self.params;
        // With no map, the one-motor method of the SCPH-1150 runs the small
        // motor.
        if self.motor_map == [0xff; 6] {
            self.rumble = Rumble {
                small: xx & 0xc0 == 0x40 && yy & 1 == 1,
                large: 0,
            };
            return;
        }
        let received = usize::from(self.length - 3);
        let mut rumble = Rumble::default();
        for (&map, &byte) in self.motor_map.iter().zip(&self.params).take(received) {
            match map {
                0x00 => rumble.small = byte & 1 != 0,
                0x01 => rumble.large = byte,
                _ => {}
            }
        }
        self.rumble = rumble;
    }
}

emu_common::state_enum!(Controller, 0 => Digital, 1 => DualShock {analog});

emu_common::state_fields!(Rumble, small, large);

emu_common::state_fields!(
    Pad,
    model, buttons, sticks, analog, config, step, command, length, params, motor_map, rumble;
    |s| matches!(s.length, 0 | 5 | 9) && s.step.unwrap_or(0) <= 9
);

impl Default for Pad {
    fn default() -> Self {
        Self::new(Controller::Digital)
    }
}
