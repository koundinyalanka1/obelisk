//! Command, response and sector FIFOs for the PS1-compatible optical drive.

mod disc;
mod xa;
mod xa_coefficients;
use disc::Mounted;
pub(crate) use disc::msf;
use obelisk_media::{CdSector, DiscToc, Region, SectorFormat};

#[cfg(test)]
mod tests;

/// Lid state when the board powers on without media.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tray {
    /// The lid is open.
    Open,
    /// The lid is closed over an empty tray.
    Empty,
}

const STAT_ERROR: u8 = 1 << 0;
const STAT_ID_ERROR: u8 = 1 << 3;
const STAT_SHELL_OPEN: u8 = 1 << 4;

const INT_COMPLETE: u8 = 2;
const INT_ACKNOWLEDGE: u8 = 3;
const INT_ERROR: u8 = 5;

const ERROR_PARAMETER_COUNT: u8 = 0x20;
const ERROR_COMMAND: u8 = 0x40;
const ERROR_NO_DISC: u8 = 0x80;

/// First response of a command with the motor stopped, in system clocks:
/// the psx-spx average for Nop "when stopped" (0x5cf4).
pub(crate) const ACK_STOPPED: u32 = 0x5cf4;
/// First response of Init (psx-spx average 0x13cce).
pub(crate) const ACK_INIT: u32 = 0x1_3cce;
/// Second response of GetID (psx-spx average 0x4a00).
pub(crate) const SECOND_GETID: u32 = 0x4a00;
/// Second response of Init. Neither source measures it without a disc;
/// this is the ps1-tests `cdrom/timing` console average with one.
pub(crate) const SECOND_INIT: u32 = 476_300;

/// Test 20h: the controller version of the SCPH-5501's PU-18 board,
/// 10 January 1997, vC2 (psx-spx).
const VERSION: [u8; 4] = [0x97, 0x01, 0x10, 0xc2];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Response {
    int: u8,
    len: u8,
    bytes: [u8; 8],
}

impl Response {
    fn new(int: u8, data: &[u8]) -> Self {
        let mut bytes = [0; 8];
        bytes[..data.len()].copy_from_slice(data);
        Self {
            int,
            len: data.len() as u8,
            bytes,
        }
    }
}

/// A response that waits for its time and for the interrupt before it to
/// be acknowledged.
#[derive(Clone, Copy, Debug, Default)]
struct Scheduled {
    ticks: u32,
    response: Response,
}

/// The guest did something the model does not implement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Unsupported;

pub(crate) struct Cdrom {
    mounted: Option<Box<Mounted>>,
    tray: Tray,
    index: u8,
    params: [u8; 16],
    param_len: u8,
    result: [u8; 16],
    result_len: u8,
    result_pos: u8,
    /// Bytes of the current response not yet read.
    unread: u8,
    enable: u8,
    flags: u8,
    /// The command being processed and the clocks until its first response.
    command: Option<u8>,
    command_ticks: u32,
    second: Option<Scheduled>,
    play_response: Option<Response>,
    last_command: u8,
    mode: u8,
    /// Shell open, latched until a Getstat after the lid closes.
    shell_open: bool,
    /// ATV0..ATV3 as written and as applied by ADPCTL bit 5.
    volume: [u8; 4],
    applied_volume: [u8; 4],
    adpctl: u8,
    coding: u8,
    line: bool,
    edge: bool,
}

impl Cdrom {
    pub(crate) fn new(tray: Tray) -> Self {
        Self {
            mounted: None,
            tray,
            index: 0,
            params: [0; 16],
            param_len: 0,
            result: [0; 16],
            result_len: 0,
            result_pos: 0,
            unread: 0,
            enable: 0,
            flags: 0,
            command: None,
            command_ticks: 0,
            second: None,
            play_response: None,
            last_command: 0,
            mode: 0,
            shell_open: tray == Tray::Open,
            volume: [0x80, 0, 0x80, 0],
            applied_volume: [0x80, 0, 0x80, 0],
            adpctl: 0,
            coding: 0,
            line: false,
            edge: false,
        }
    }

    /// Power-on state with the same tray.
    pub(crate) fn reset(&mut self) {
        let mut mounted = self.mounted.take();
        if let Some(drive) = &mut mounted {
            drive.reset();
        }
        *self = Self::new(self.tray);
        self.mounted = mounted;
    }

    #[cfg(test)]
    pub(crate) fn tray(&self) -> Tray {
        self.tray
    }

    fn stat(&self) -> u8 {
        self.mounted.as_ref().map_or(0, |d| d.stat())
            | if self.shell_open { STAT_SHELL_OPEN } else { 0 }
    }

    pub(crate) fn eject(&mut self) {
        self.mounted = None;
        self.play_response = None;
        self.tray = Tray::Open;
        self.shell_open = true;
        self.command = None;
        self.param_len = 0;
        let lid = self.error(0x08);
        self.second = None;
        if self.flags & 7 == 0 {
            self.deliver(lid)
        } else {
            self.second = Some(Scheduled {
                ticks: 0,
                response: lid,
            });
        }
    }

    pub(crate) fn close(&mut self, media: Option<(DiscToc, Option<Region>)>) {
        self.tray = Tray::Empty;
        self.play_response = None;
        self.mounted = media.map(|(toc, region)| Box::new(Mounted::new(toc, region)));
    }

    pub(crate) fn mount(&mut self, toc: DiscToc, region: Option<Region>) {
        self.tray = Tray::Empty;
        self.shell_open = false;
        self.mounted = Some(Box::new(Mounted::new(toc, region)));
    }

    fn accepts_sector(&self, drive: &Mounted) -> bool {
        drive.playing() || (self.flags & 7 == 0 && self.command.is_none() && self.second.is_none())
    }

    /// The physical LBA that is ready for a host read.
    pub(crate) fn sector_request(&self) -> Option<u32> {
        let drive = self.mounted.as_ref()?;
        (drive.due() && self.accepts_sector(drive)).then(|| drive.next_lba())
    }

    pub(crate) fn supply(&mut self, data: &CdSector, kind: Option<SectorFormat>) {
        let drive = self
            .mounted
            .as_mut()
            .expect("mounted drive requested a sector");
        if drive.playing() {
            if let Some(response) = drive.accept_audio(data, kind, self.mode) {
                self.queue_play_response(response);
            }
        } else if let Some(response) = drive.accept(data, kind, self.mode) {
            self.deliver(response);
        }
    }

    fn queue_play_response(&mut self, response: Response) {
        if self.flags & 7 == 0 {
            self.deliver(response);
        } else {
            self.play_response = Some(response);
        }
    }

    pub(crate) fn audio_sample(&mut self) -> [i16; 2] {
        let Some(drive) = &mut self.mounted else {
            return [0; 2];
        };
        let [l, r] = drive
            .audio_sample(self.mode & 0x80 != 0, self.adpctl != 0)
            .map(i32::from);
        let [ll, lr, rr, rl] = self.applied_volume.map(i32::from);
        [l * ll + r * rl, l * lr + r * rr].map(|v| (v >> 7).clamp(-32768, 32767) as i16)
    }

    pub(crate) fn drain_words(&mut self, limit: u32, put: impl FnMut([u8; 4]) -> bool) -> u32 {
        self.mounted
            .as_mut()
            .map_or(0, |disc| disc.drain_words(limit, put))
    }

    pub(crate) fn available(&self) -> usize {
        self.mounted.as_ref().map_or(0, |d| d.available())
    }

    /// DREQ starts a block. Once granted, a block reads through its programmed
    /// word count, including RDDATA padding at the end of a loaded sector.
    pub(crate) fn dma_ready(&self, first: bool) -> bool {
        if first {
            self.available() != 0
        } else {
            self.mounted.as_ref().is_some_and(|disc| disc.fifo_loaded())
        }
    }

    fn busy(&self) -> bool {
        self.command.is_some()
    }

    pub(crate) fn idle(&self) -> bool {
        self.command.is_none()
            && self.second.is_none()
            && self.play_response.is_none()
            && !self.mounted.as_ref().is_some_and(|d| d.streaming())
    }

    pub(crate) fn ticks_to_event(&self) -> u32 {
        if self.edge {
            return 1;
        }
        // A blocked data sector cannot wake the CPU. Its countdown still
        // saturates in advance(). CD register accesses end the CPU burst,
        // so an IRQ acknowledgement rechecks an overdue sector immediately.
        // CD-DA keeps its own deadline even with an outstanding interrupt.
        let mut ticks = self
            .mounted
            .as_deref()
            .filter(|drive| self.accepts_sector(drive))
            .map_or(u32::MAX, Mounted::ticks_to_sector);
        if self.flags & 7 != 0 {
            return ticks;
        }
        if self.play_response.is_some() {
            return 1;
        }
        if self.command.is_some() {
            ticks = ticks.min(self.command_ticks.max(1));
        }
        if let Some(second) = &self.second {
            ticks = ticks.min(second.ticks.max(1));
        }
        ticks
    }

    fn update_line(&mut self) {
        let line = self.enable & self.flags & 0x1f != 0;
        if line && !self.line {
            self.edge = true;
        }
        self.line = line;
    }

    pub(crate) fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.edge)
    }

    pub(crate) fn read(&mut self, offset: u32) -> Result<u8, Unsupported> {
        Ok(match offset {
            0 => {
                self.index
                    | (u8::from(self.param_len == 0) << 3)
                    | (u8::from(self.param_len < 16) << 4)
                    | (u8::from(self.unread != 0) << 5)
                    | (u8::from(self.available() != 0) << 6)
                    | (u8::from(self.busy()) << 7)
            }
            1 => {
                let pos = usize::from(self.result_pos);
                let byte = if self.result_pos < self.result_len {
                    self.result[pos]
                } else {
                    0
                };
                // Past the response the buffer reads zeros to 16 bytes,
                // then repeats.
                self.result_pos = (self.result_pos + 1) % 16;
                self.unread = self.unread.saturating_sub(1);
                byte
            }
            2 => self
                .mounted
                .as_mut()
                .and_then(|d| d.pop())
                .ok_or(Unsupported)?,
            _ if self.index & 1 == 0 => 0xe0 | self.enable,
            _ => 0xe0 | self.flags,
        })
    }

    pub(crate) fn write(&mut self, offset: u32, value: u8) -> Result<(), Unsupported> {
        match (self.index, offset) {
            (_, 0) => self.index = value & 3,
            (0, 1) => {
                // The firmware can issue Init again after INT3. Hardware
                // drops the duplicate while the original INT2 is pending.
                if self.second.is_some() && self.last_command == 0x0a && value == 0x0a {
                    return Ok(());
                }
                // The HC05 has one command latch. Until it services the write,
                // a later opcode can replace it (PSX-SPX, BUSYSTS). Keep the
                // pending service time and let execute drain the parameter FIFO
                // once, after any outstanding interrupt has been acknowledged.
                if !self.busy() {
                    self.command_ticks = if value == 0x0a { ACK_INIT } else { ACK_STOPPED };
                }
                self.second = None;
                self.command = Some(value);
            }
            (0, 2) => {
                if self.param_len == 16 {
                    return Err(Unsupported);
                }
                self.params[usize::from(self.param_len)] = value;
                self.param_len += 1;
            }
            // Sector buffer writes need sound-map data the model lacks.
            (0, 3) if value & 0x40 != 0 => return Err(Unsupported),
            (0, 3) => {
                if let Some(d) = &mut self.mounted {
                    d.request(value & 0x80 != 0);
                }
            }
            (1, 1) => return Err(Unsupported),
            (1, 2) => {
                self.enable = value & 0x1f;
                self.update_line();
            }
            (1, 3) => {
                if value & 0x80 != 0 {
                    return Err(Unsupported);
                }
                self.flags &= !(value & 0x1f);
                // psx-spx: acknowledging the interrupt drains the response.
                if value & 7 != 0 {
                    self.result = [0; 16];
                    self.result_len = 0;
                    self.result_pos = 0;
                    self.unread = 0;
                }
                if value & 0x40 != 0 {
                    self.param_len = 0;
                }
                self.update_line();
            }
            (2, 1) => self.coding = value,
            (2, 2) => self.volume[0] = value,
            (2, 3) => self.volume[1] = value,
            (3, 1) => self.volume[2] = value,
            (3, 2) => self.volume[3] = value,
            (3, 3) => {
                if value & 0x20 != 0 {
                    self.applied_volume = self.volume;
                }
                self.adpctl = value & 1;
            }
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    /// Runs the controller for `ticks` system clocks.
    pub(crate) fn advance(&mut self, ticks: u32) -> Result<(), Unsupported> {
        if let Some(d) = &mut self.mounted {
            d.advance(ticks);
            if let Some(response) = d.end_audio(self.mode) {
                self.queue_play_response(response);
            }
        }
        if let Some(command) = self.command {
            self.command_ticks = self.command_ticks.saturating_sub(ticks);
            // A response waits while an earlier interrupt is unacknowledged.
            if self.command_ticks == 0 && self.flags & 7 == 0 {
                self.command = None;
                self.execute(command)?;
                return Ok(());
            }
        }
        if let Some(second) = &mut self.second {
            second.ticks = second.ticks.saturating_sub(ticks);
            if second.ticks == 0 && self.flags & 7 == 0 {
                let response = second.response;
                self.second = None;
                self.deliver(response);
            }
        }
        if self.flags & 7 == 0
            && let Some(response) = self.play_response.take()
        {
            self.deliver(response);
        }
        Ok(())
    }

    fn deliver(&mut self, response: Response) {
        let len = usize::from(response.len);
        self.result = [0; 16];
        self.result[..len].copy_from_slice(&response.bytes[..len]);
        self.result_len = response.len;
        self.result_pos = 0;
        self.unread = response.len;
        self.flags = (self.flags & !7) | response.int;
        self.update_line();
    }

    fn error(&self, code: u8) -> Response {
        Response::new(INT_ERROR, &[self.stat() | STAT_ERROR, code])
    }

    fn execute(&mut self, command: u8) -> Result<(), Unsupported> {
        self.last_command = command;
        let params = self.params;
        let count = usize::from(self.param_len);
        self.param_len = 0;
        let params = &params[..count];
        let stat = self.stat();
        let mounted = self
            .mounted
            .as_mut()
            .and_then(|d| d.command(command, params, self.mode));
        let (first, second) = if let Some(result) = mounted {
            result
        } else {
            match command {
                0x01 if count == 0 => {
                    // Getstat reports the latch, then clears it if the lid is
                    // closed.
                    self.shell_open = self.tray == Tray::Open;
                    (Response::new(INT_ACKNOWLEDGE, &[stat]), None)
                }
                0x0a if count == 0 => {
                    if let Some(d) = &mut self.mounted {
                        d.reset();
                    }
                    self.mode = 0x20;
                    let done = Scheduled {
                        ticks: SECOND_INIT,
                        response: Response::new(INT_COMPLETE, &[stat]),
                    };
                    (Response::new(INT_ACKNOWLEDGE, &[stat]), Some(done))
                }
                0x0e if count == 1 => {
                    self.mode = params[0];
                    (Response::new(INT_ACKNOWLEDGE, &[stat]), None)
                }
                0x19 if count == 1 && params[0] == 0x20 => {
                    (Response::new(INT_ACKNOWLEDGE, &VERSION), None)
                }
                0x19 if count == 1 && params[0] == 0x21 => {
                    let door = u8::from(self.tray == Tray::Open) << 1;
                    (Response::new(INT_ACKNOWLEDGE, &[door]), None)
                }
                0x1a if count == 0 => match self.tray {
                    Tray::Open => (self.error(ERROR_NO_DISC), None),
                    Tray::Empty => {
                        let missing = Scheduled {
                            ticks: SECOND_GETID,
                            response: Response::new(
                                INT_ERROR,
                                &[STAT_ID_ERROR, 0x40, 0, 0, 0, 0, 0, 0],
                            ),
                        };
                        (Response::new(INT_ACKNOWLEDGE, &[stat]), Some(missing))
                    }
                },
                // Commands that need a disc, with their parameter counts.
                0x02..=0x09 | 0x0b..=0x0d | 0x10..=0x16 | 0x1b | 0x1d => {
                    let expected = match command {
                        0x02 => count == 3,
                        0x03 => count <= 1,
                        0x0d | 0x1d => count == 2,
                        0x12 | 0x14 => count == 1,
                        _ => count == 0,
                    };
                    if expected && self.mounted.is_some() {
                        return Err(Unsupported);
                    }
                    let code = if expected {
                        ERROR_NO_DISC
                    } else {
                        ERROR_PARAMETER_COUNT
                    };
                    (self.error(code), None)
                }
                0x01 | 0x0a | 0x0e | 0x1a => (self.error(ERROR_PARAMETER_COUNT), None),
                0x00 | 0x17 | 0x18 | 0x20..=0x4f | 0x60..=0xff => (self.error(ERROR_COMMAND), None),
                // Getparam, other Test functions, Reset, ReadTOC, the unlock
                // commands and anything else the empty tray does not document.
                _ => return Err(Unsupported),
            }
        };
        if first.int == INT_ACKNOWLEDGE
            && matches!(command, 0x03 | 0x06 | 0x08..=0x0a | 0x15 | 0x16 | 0x1b)
        {
            self.play_response = None;
        }
        self.deliver(first);
        self.second = second;
        Ok(())
    }
}

emu_common::state_enum!(Tray, 0 => Open, 1 => Empty);

emu_common::state_fields!(Response, int, len, bytes ; |s| (1..=5).contains(&s.int) && s.len <= 8);

emu_common::state_fields!(Scheduled, ticks, response);

impl emu_common::state::State for Cdrom {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.tray.state(stream)?;
        self.index.state(stream)?;
        self.params.state(stream)?;
        self.param_len.state(stream)?;
        self.result.state(stream)?;
        self.result_len.state(stream)?;
        self.result_pos.state(stream)?;
        self.unread.state(stream)?;
        self.enable.state(stream)?;
        self.flags.state(stream)?;
        self.command.state(stream)?;
        self.command_ticks.state(stream)?;
        self.second.state(stream)?;
        self.play_response.state(stream)?;
        self.last_command.state(stream)?;
        self.mode.state(stream)?;
        self.shell_open.state(stream)?;
        self.volume.state(stream)?;
        self.applied_volume.state(stream)?;
        self.adpctl.state(stream)?;
        self.coding.state(stream)?;
        self.line.state(stream)?;
        self.edge.state(stream)?;
        stream.existing(self.mounted.as_deref_mut())?;
        if stream.reading()
            && !(self.index <= 3
                && self.param_len <= 16
                && self.result_len <= 16
                && self.result_pos < 16
                && self.unread <= 16)
        {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}
