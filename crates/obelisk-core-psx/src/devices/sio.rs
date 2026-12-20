//! SIO0, the controller and memory card port at `0x1f801040`–`0x1f80104f`,
//! with digital pads, DualShocks and memory card 1.
//!
//! Register rules follow psx-spx (<https://psx-spx.consoledev.net/serialinterfacessio/>)
//! and the pad protocol its controller chapter
//! (<https://psx-spx.consoledev.net/controllersandmemorycards/>). What they
//! leave open is refused, not invented.

mod card;
mod link;
pub(super) use link::LinkPort;
mod pad;
#[cfg(test)]
mod tests;

pub use card::CARD_SIZE;
use card::Card;
pub(crate) use pad::Pad;
pub use pad::{Controller, Rumble, STICKS_CENTERED};

/// /ACK falls this many clocks after a byte ends: psx-spx gives about 1,500
/// clocks from the start of the byte at the standard `0088h` rate, whose
/// byte takes 1,088.
pub(crate) const ACK_DELAY: u32 = 1_500 - 1_088;
/// /ACK stays low for the protocol minimum, 2 µs (psx-spx). Console pads
/// hold it for about 100 clocks, but the CPU does not yet model I/O wait
/// states, so the kernel acknowledges sooner than on a console and would
/// catch a 100-clock pulse still low; SR bit 9 would then stay set and the
/// next byte raise no IRQ7.
pub(crate) const ACK_LOW: u32 = 68;

const CR_TXEN: u16 = 1 << 0;
const CR_DTR: u16 = 1 << 1;
const CR_RXEN: u16 = 1 << 2;
const CR_ACKNOWLEDGE: u16 = 1 << 4;
const CR_RESET: u16 = 1 << 6;
const CR_TX_IRQ: u16 = 1 << 10;
const CR_RX_IRQ: u16 = 1 << 11;
const CR_ACK_IRQ: u16 = 1 << 12;
const CR_PORT: u16 = 1 << 13;

/// A device's answer to a byte: the byte it sends back and, if it then
/// pulls /ACK low, the clocks from the end of the byte until it does.
type Reply = Option<(u8, Option<u32>)>;

/// The guest did something the model does not implement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Unsupported;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ack {
    High,
    /// Clocks until /ACK falls.
    Pending(u32),
    /// Clocks until /ACK rises again.
    Low(u32),
}

pub(crate) struct Sio0 {
    rx: [u8; 8],
    rx_len: u8,
    /// The byte being shifted out and the clocks left in it.
    shifting: Option<u8>,
    shift_ticks: u32,
    byte_ticks: u32,
    bit_ticks: u32,
    pending: Option<u8>,
    ack: Ack,
    mode: u16,
    ctrl: u16,
    baud: u16,
    irq: bool,
    edge: bool,
    pads: [Option<Pad>; 2],
    /// Memory card 1, in port 1. Port 2 has no card.
    card: Option<Card>,
}

impl Sio0 {
    /// A pad in port 1 with a formatted, empty memory card, and an empty
    /// port 2. Allocates the card image.
    pub(crate) fn new() -> Option<Self> {
        let pads = [Some(Pad::new(Controller::Digital)), None];
        Some(Self::with(pads, Some(Card::new()?)))
    }

    fn with(pads: [Option<Pad>; 2], card: Option<Card>) -> Self {
        Self {
            rx: [0; 8],
            rx_len: 0,
            shifting: None,
            shift_ticks: 0,
            byte_ticks: 0,
            bit_ticks: 0,
            pending: None,
            ack: Ack::High,
            mode: 0,
            ctrl: 0,
            baud: 0,
            irq: false,
            edge: false,
            pads,
            card,
        }
    }

    /// Power-on state of the port. The pads stay connected with their
    /// buttons; the card, which has no reset line, keeps its contents and
    /// FLAG.
    pub(crate) fn reset(&mut self) {
        let baud = self.baud;
        let card = self.card.take();
        *self = Self::with(self.pads, card);
        self.baud = baud;
        self.release_devices();
    }

    /// The 128 KiB card image the frontend persists as save RAM.
    pub(crate) fn card_ptr(&mut self) -> *mut u8 {
        self.card
            .as_mut()
            .map_or(core::ptr::null_mut(), Card::image_ptr)
    }

    /// Plugs `controller` into `port` at its power-on state, or unplugs the
    /// port. The same model plugged in again keeps its state.
    pub(crate) fn set_controller(&mut self, port: usize, controller: Option<Controller>) {
        let selected = self.ctrl & CR_DTR != 0;
        let slot = &mut self.pads[port];
        match (slot.as_ref(), controller) {
            (Some(pad), Some(model)) if pad.is(model) => {}
            (_, Some(model)) => {
                let mut pad = Pad::new(model);
                // A controller plugged in mid-exchange waits for /CS to rise.
                if selected {
                    pad.mute();
                }
                *slot = Some(pad);
            }
            (_, None) => *slot = None,
        }
    }

    /// Sets the pressed buttons, in the PS1 switch layout, and the stick
    /// bytes of the controller in `port`, if any.
    pub(crate) fn set_input(&mut self, port: usize, buttons: u16, sticks: [u8; 4]) {
        if let Some(pad) = &mut self.pads[port] {
            pad.set_input(buttons, sticks);
        }
    }

    /// Shorthand for a digital pad with `pressed` buttons, or an empty port.
    pub(crate) fn set_pad(&mut self, port: usize, pressed: Option<u16>) {
        self.set_controller(port, pressed.map(|_| Controller::Digital));
        if let Some(pressed) = pressed {
            self.set_input(port, pressed, STICKS_CENTERED);
        }
    }

    /// The motors of the controller in `port`; a digital pad has none.
    pub(crate) fn rumble(&self, port: usize) -> Rumble {
        self.pads[port]
            .as_ref()
            .map_or(Rumble::default(), Pad::rumble)
    }

    pub(crate) fn idle(&self) -> bool {
        self.shifting.is_none() && self.ack == Ack::High
    }

    pub(crate) fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.edge)
    }

    fn release_devices(&mut self) {
        for pad in self.pads.iter_mut().flatten() {
            pad.release();
        }
        if let Some(card) = &mut self.card {
            card.release();
        }
    }

    fn ack_low(&self) -> bool {
        matches!(self.ack, Ack::Low(_))
    }

    fn update_irq(&mut self) {
        if self.ctrl & CR_ACK_IRQ != 0 && self.ack_low() && !self.irq {
            self.irq = true;
            self.edge = true;
        }
    }

    pub(crate) fn stable_status(&self) -> Option<u32> {
        // TX ready can rise one bit into the current byte, before the byte/ACK
        // deadline. Scalar reads cover that interval.
        if self.shifting.is_some()
            && self.pending.is_none()
            && self.byte_ticks - self.shift_ticks < self.bit_ticks
        {
            return None;
        }
        Some(self.status())
    }

    fn status(&self) -> u32 {
        let tx_ready = self.pending.is_none()
            && (self.shifting.is_none() || self.byte_ticks - self.shift_ticks >= self.bit_ticks);
        u32::from(tx_ready)
            | (u32::from(self.rx_len != 0) << 1)
            | (u32::from(self.shifting.is_none() && self.pending.is_none()) << 2)
            | (u32::from(self.ack_low()) << 7)
            | (u32::from(self.irq) << 9)
    }

    pub(crate) fn read(&mut self, offset: u32, bytes: usize) -> Result<u32, Unsupported> {
        let value = match (offset, bytes) {
            (0, 1) => {
                let byte = self.rx[0];
                self.rx.copy_within(1.., 0);
                self.rx[7] = 0;
                self.rx_len = self.rx_len.saturating_sub(1);
                return Ok(u32::from(byte));
            }
            (4..=7, _) => self.status() >> ((offset - 4) * 8),
            (8, 2) => u32::from(self.mode),
            (10, 2) => u32::from(self.ctrl),
            (14, 2) => u32::from(self.baud),
            _ => return Err(Unsupported),
        };
        Ok(value & (u32::MAX >> ((4 - bytes) * 8)))
    }

    pub(crate) fn write(
        &mut self,
        offset: u32,
        bytes: usize,
        value: u32,
    ) -> Result<(), Unsupported> {
        match (offset, bytes) {
            (0, _) => {
                if self.ctrl & CR_TXEN == 0 {
                    return Err(Unsupported);
                }
                let byte = value as u8;
                if self.shifting.is_none() {
                    self.start(byte)?;
                } else {
                    // A byte written while one waits replaces it.
                    self.pending = Some(byte);
                }
            }
            (8, 2) => self.mode = value as u16,
            (10, 2) => self.write_ctrl(value as u16)?,
            (14, 2) => self.baud = value as u16,
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    fn write_ctrl(&mut self, value: u16) -> Result<(), Unsupported> {
        if value & CR_RESET != 0 {
            self.reset();
            return Ok(());
        }
        if value & (CR_TX_IRQ | CR_RX_IRQ) != 0 {
            return Err(Unsupported);
        }
        let selected = |ctrl: u16| (ctrl & CR_DTR != 0).then_some(ctrl & CR_PORT);
        if selected(value) != selected(self.ctrl) {
            self.release_devices();
        }
        self.ctrl = value & !(CR_ACKNOWLEDGE | CR_RESET);
        if value & CR_ACKNOWLEDGE != 0 {
            self.irq = false;
        }
        // SR bit 9 is a level: a still-low /ACK sets it again.
        self.update_irq();
        Ok(())
    }

    fn start(&mut self, byte: u8) -> Result<(), Unsupported> {
        // SIO0 needs 8-bit characters without parity, clock high when idle.
        if self.mode & 0x13c != 0x0c {
            return Err(Unsupported);
        }
        let factor = [1, 1, 16, 64][usize::from(self.mode & 3)];
        self.bit_ticks = ((u32::from(self.baud) * factor) & !1).max(1);
        self.byte_ticks = self.bit_ticks * 8;
        self.shift_ticks = self.byte_ticks;
        self.shifting = Some(byte);
        Ok(())
    }

    pub(crate) fn ticks_to_event(&self) -> u32 {
        let shift = if self.shifting.is_some() {
            self.shift_ticks
        } else {
            u32::MAX
        };
        match self.ack {
            Ack::Pending(left) | Ack::Low(left) => shift.min(left),
            Ack::High => shift,
        }
    }

    /// Runs the port for `ticks` clocks.
    pub(crate) fn advance(&mut self, mut ticks: u32) -> Result<(), Unsupported> {
        while ticks != 0 && !self.idle() {
            let step = ticks.min(self.ticks_to_event());
            ticks -= step;
            self.ack = match self.ack {
                Ack::Pending(left) if left == step => Ack::Low(ACK_LOW),
                Ack::Pending(left) => Ack::Pending(left - step),
                Ack::Low(left) if left == step => Ack::High,
                Ack::Low(left) => Ack::Low(left - step),
                Ack::High => Ack::High,
            };
            self.update_irq();
            if let Some(tx) = self.shifting {
                self.shift_ticks -= step;
                if self.shift_ticks == 0 {
                    self.finish(tx)?;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, tx: u8) -> Result<(), Unsupported> {
        self.shifting = None;
        let selected = self.ctrl & CR_DTR != 0;
        let port = usize::from(self.ctrl & CR_PORT != 0);
        let mut reply = None;
        if selected {
            // The address byte picks at most one device; the others fall
            // silent.
            if let Some(pad) = &mut self.pads[port] {
                reply = pad.exchange(tx)?;
            }
            if port == 0
                && let Some(card) = &mut self.card
            {
                reply = reply.or(card.exchange(tx)?);
            }
        }
        // With nothing driving it, the data line idles high.
        let (rx, ack) = reply.unwrap_or((0xff, None));
        if selected || self.ctrl & CR_RXEN != 0 {
            // Incoming bits feed every unused stage. A full FIFO replaces
            // its last byte. After RXRDY clears, the remaining copies shift
            // out on subsequent reads (psx-spx, SIO DR Read Notes).
            self.rx[usize::from(self.rx_len.min(7))..].fill(rx);
            self.rx_len = (self.rx_len + 1).min(8);
            self.ctrl &= !CR_RXEN;
        }
        if let Some(delay) = ack {
            self.ack = Ack::Pending(delay);
        }
        if let Some(next) = self.pending.take() {
            self.start(next)?;
        }
        Ok(())
    }
}

emu_common::state_enum!(Ack, 0 => High, 1 => Pending(ticks), 2 => Low(ticks));

impl emu_common::state::State for Sio0 {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.rx.state(stream)?;
        self.rx_len.state(stream)?;
        self.shifting.state(stream)?;
        self.shift_ticks.state(stream)?;
        self.byte_ticks.state(stream)?;
        self.bit_ticks.state(stream)?;
        self.pending.state(stream)?;
        self.ack.state(stream)?;
        self.mode.state(stream)?;
        self.ctrl.state(stream)?;
        self.baud.state(stream)?;
        self.irq.state(stream)?;
        self.edge.state(stream)?;
        self.pads.state(stream)?;
        stream.existing(self.card.as_mut())?;
        if stream.reading() && self.rx_len > 8 {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}
