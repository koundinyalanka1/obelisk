use super::CARD_SIZE;
use crate::devices::sio::{Controller, Pad, Rumble};
use emu_common::{PageRam, state_fields};

// Save RAM is the 8 MiB data area. Spare bytes are computed per page so
// writes through the frontend's persistent pointer are visible immediately.
pub(super) struct Sio2 {
    pub card: PageRam<CARD_SIZE>,
    state: Protocol,
    pub(super) taps: Taps,
    pub(super) registers: Registers,
}

// The serialized buffers remain large enough for older recordings.
// Transfers use the 256-byte capacities described by PS2SDK's
// SIO2 FIFO status register. A size above 256 is undocumented.
const FIFO: usize = 256;
fn length(bits: u32) -> usize {
    let n = bits as usize & 511;
    if n > FIFO {
        emu_common::probe::gap("SIO2-length", n as u32);
    }
    n.min(FIFO)
}

// Port and interrupt registers are an optional save extension. Older
// snapshots only stored the descriptors, queues and peripheral state.
// Bit positions follow the public PS2SDK SIO2 register definitions.
#[derive(Default, PartialEq)]
pub(super) struct Registers {
    port: [u32; 8],
    pending: u8,
    fifo_errors: u32,
}
state_fields!(Registers, port, pending, fifo_errors; |r| r.pending & !3 == 0 && r.fifo_errors & !0x08000400 == 0);

impl Registers {
    fn complete(&mut self, ctrl: u32, missing_ack: bool) -> bool {
        let error = missing_ack && ctrl & (1 << 5) == 0;
        self.pending |= 1 | (u8::from(error) << 1);
        ctrl & (1 << 9) != 0 || (error && ctrl & (1 << 8) != 0)
    }
}
// The first two frontend ports are still the first sockets. The next
// three belong to the first multitap, and the last three to the second.
// A multitap is present only while at least one extra pad is attached.
#[derive(Default)]
pub(super) struct Taps {
    pads: [Option<Pad>; 6],
    pressure: [bool; 6],
    buttons: [u16; 6],
    pad: [u8; 2],
    card: [u8; 2],
}

state_fields!(Taps, pads, pressure, buttons, pad, card;
    |s| s.pad.iter().chain(&s.card).all(|&slot| slot < 4));

impl Taps {
    pub(super) fn attached(&self, port: usize) -> bool {
        self.pads[3 * port..][..3].iter().any(Option::is_some)
    }

    // Command and response positions used by the public PS2SDK
    // MTAPMAN driver. Controller and card routing latch independently.
    fn exchange(&mut self, port: usize, data: &[u8], reply: &mut [u8]) -> bool {
        let index = port & 1;
        if !self.attached(index) {
            return false;
        }
        match data {
            [_, 0x12 | 0x13, ..] if data.len() >= 6 => {
                reply[1..6].copy_from_slice(&[0x80, 0x5a, 4, 0, 0x5a]);
            }
            [_, cmd @ (0x21 | 0x22), slot, ..] if data.len() >= 7 => {
                let selection = if *cmd == 0x21 {
                    &mut self.pad
                } else {
                    &mut self.card
                };
                let answer = if *slot < 4 {
                    selection[index] = *slot;
                    *slot
                } else {
                    0x66
                };
                reply[1..7].copy_from_slice(&[0x80, 0x5a, 0, 0, answer, 0x5a]);
            }
            _ => {
                emu_common::probe::gap(
                    "SIO2-multitap-command",
                    u32::from(data.get(1).copied().unwrap_or(0)),
                );
                return false;
            }
        }
        true
    }
}

impl Default for Protocol {
    fn default() -> Self {
        Self {
            desc: [0; 16],
            tx: [0; 1024],
            rx: [0; 1024],
            sent: 0,
            head: 0,
            len: 0,
            slot: 0,
            pads: [None; 2],
            buttons: [0; 2],
            pressure: [false; 2],
            cursor: 0,
            term: 0x55,
            status: 0,
            ctrl: 0,
        }
    }
}
struct Protocol {
    desc: [u32; 16],
    tx: [u8; 1024],
    rx: [u8; 1024],
    sent: usize,
    head: usize,
    len: usize,
    slot: usize,
    pads: [Option<Pad>; 2],
    buttons: [u16; 2],
    pressure: [bool; 2],
    cursor: usize,
    term: u8,
    status: u32,
    ctrl: u32,
}
state_fields!(Protocol,desc,tx,rx,sent,head,len,slot,pads,buttons,pressure,cursor,term,status,ctrl;
 |s|s.sent<=1024&&s.head<1024&&s.len<=1024&&s.slot<16&&s.cursor<16384*528);
impl emu_common::state::State for Sio2 {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.state.state(s)
    }
}
impl Sio2 {
    pub fn new() -> Option<Self> {
        let mut card = PageRam::new()?;
        format(card.as_mut_slice());
        let mut s = Self {
            card,
            state: Protocol::default(),
            taps: Taps::default(),
            registers: Registers::default(),
        };
        s.reset();
        Some(s)
    }
    pub fn reset(&mut self) {
        self.registers = Registers::default();
        self.taps = Taps::default();
        self.state = Protocol {
            term: 0x55,
            ..Default::default()
        }
    }
    pub fn input(&mut self, port: usize, model: Option<Controller>, buttons: u16, sticks: [u8; 4]) {
        let (p, pressure, pressed) = if port < 2 {
            (
                &mut self.state.pads[port],
                &mut self.state.pressure[port],
                &mut self.state.buttons[port],
            )
        } else {
            let i = port - 2;
            let Some(p) = self.taps.pads.get_mut(i) else {
                return;
            };
            (p, &mut self.taps.pressure[i], &mut self.taps.buttons[i])
        };
        if let Some(model) = model {
            if p.is_none_or(|p| !p.is(model)) {
                *p = Some(Pad::new(model));
                *pressure = false;
            }
            p.as_mut().unwrap().set_input(buttons, sticks);
            *pressed = buttons;
        } else if p.take().is_some() && port >= 2 {
            let physical = (port - 2) / 3;
            *pressed = 0;
            *pressure = false;
            if !self.taps.attached(physical) {
                self.taps.pad[physical] = 0;
                self.taps.card[physical] = 0;
            }
        }
    }
    pub fn rumble(&self, port: usize) -> Rumble {
        let pad = if port < 2 {
            self.state.pads.get(port)
        } else {
            self.taps.pads.get(port - 2)
        };
        pad.and_then(Option::as_ref)
            .map(Pad::rumble)
            .unwrap_or_default()
    }
    pub fn read(&mut self, at: usize) -> u32 {
        let s = &mut self.state;
        match at {
            0..=63 => s.desc[at / 4],
            0x40..=0x5f => self.registers.port[(at - 0x40) / 4],
            0x64 if s.len > 0 => {
                let b = s.rx[s.head];
                s.head = (s.head + 1) % 1024;
                s.len -= 1;
                b as u32
            }
            0x68 => s.ctrl,
            0x6c => {
                let idle = u32::from(s.ctrl & 1 == 0);
                (s.status & !0x1f00) | (idle << 12) | (s.slot as u32) << 8
            }
            0x70 => 15,
            0x74 => {
                self.registers.fifo_errors
                    | s.sent.min(FIFO) as u32
                    | ((s.len.min(FIFO) as u32) << 16)
            }
            0x80 => self.registers.pending.into(),
            0x64 => {
                self.registers.fifo_errors |= 1 << 27;
                0
            }
            _ => {
                emu_common::probe::register(0x1f808200 | at as u32, false);
                0
            }
        }
    }
    /// A transfer descriptor, for `ps2-debug` DMA traces.
    pub fn debug_desc(&self, k: usize) -> u32 {
        self.state.desc[k % 16]
    }
    /// A DMA grant covers a whole word. Stall before updating the FIFO
    /// or MADR when its payload would overflow. Padding occupies no space.
    pub fn dma_in(&mut self, word: [u8; 4], block: usize, pos: usize) -> Option<bool> {
        let n = length(self.state.desc[block % 16] >> 8);
        let take = n.saturating_sub(pos).min(4);
        if take == 0 {
            return Some(false);
        }
        let s = &mut self.state;
        if s.sent + take > FIFO {
            return None;
        }
        s.tx[s.sent..s.sent + take].copy_from_slice(&word[..take]);
        s.sent += take;
        Some(self.resume())
    }
    /// The receive DMA word at `pos` within the block of transfer `block`,
    /// padded past its reply. None until that transfer has been exchanged.
    pub fn dma_out(&mut self, block: usize, pos: usize) -> Option<[u8; 4]> {
        let s = &mut self.state;
        let m = length(s.desc[block % 16] >> 18);
        let take = m.saturating_sub(pos).min(4);
        if s.len < take {
            return None;
        }
        let mut word = [0; 4];
        for b in &mut word[..take] {
            *b = s.rx[s.head];
            s.head = (s.head + 1) % 1024;
            s.len -= 1;
        }
        Some(word)
    }
    #[cfg(test)]
    pub fn write(&mut self, at: usize, v: u32) -> bool {
        self.write_masked(at, v, u32::MAX)
    }
    pub fn write_masked(&mut self, at: usize, v: u32, lanes: u32) -> bool {
        let s = &mut self.state;
        let merge = |old| (old & !lanes) | (v & lanes);
        match at {
            0..=63 => s.desc[at / 4] = merge(s.desc[at / 4]),
            0x40..=0x5f => {
                let port = &mut self.registers.port[(at - 0x40) / 4];
                *port = merge(*port);
                emu_common::probe::gap("SIO2-port-timing", 0x1f808200 | at as u32);
            }
            0x60 => {
                if s.sent >= FIFO {
                    self.registers.fifo_errors |= 1 << 10;
                    return false;
                }
                s.tx[s.sent] = v as u8;
                s.sent += 1;
                return self.resume();
            }
            0x68 => {
                // ps2-debug: SIO2 control writes.
                if super::debug_env("OBELISK_PS2_CARD") {
                    eprintln!(
                        "SIO2 CTRL {v:#x} slot={} sent={} len={}",
                        s.slot, s.sent, s.len
                    );
                }
                s.ctrl = merge(s.ctrl);
                // A high-lane store changes interrupt enables without
                // replaying a low-byte command.
                if lanes & 0xff == 0 {
                    return false;
                }
                // Drivers queue bytes after 3bch and then write 3bdh.
                // START wins over the reset bits in the same write.
                if s.ctrl & 1 != 0 {
                    return self.drain();
                }
                if s.ctrl & 4 != 0 {
                    s.slot = 0;
                    s.status = 0;
                }
                if s.ctrl & 8 != 0 {
                    s.sent = 0;
                    s.head = 0;
                    s.len = 0;
                    self.registers.fifo_errors = 0;
                }
            }
            0x80 => self.registers.pending &= !(v & lanes) as u8,
            _ => emu_common::probe::register(0x1f808200 | at as u32, true),
        }
        false
    }

    // A transmit write or a receive read can unblock the next
    // descriptor. Return the interrupt edge to the bus in both cases.
    pub fn resume(&mut self) -> bool {
        self.state.ctrl & 1 != 0 && self.drain()
    }

    // START can precede, follow or split the DMA. Only a started
    // descriptor may poll a pad, modify a card or expose a reply.
    fn drain(&mut self) -> bool {
        loop {
            let s = &mut self.state;
            let desc = s.desc[s.slot];
            let n = length(desc >> 8);
            if n == 0 {
                break;
            }
            if s.sent < n || s.len + length(desc >> 18) > FIFO {
                return false;
            }
            self.exchange(desc, n);
            let s = &mut self.state;
            s.tx.copy_within(n..s.sent, 0);
            s.sent -= n;
            s.slot = (s.slot + 1) % 16;
            if s.slot == 0 {
                // A full queue has no terminating zero descriptor.
                break;
            }
        }
        let s = &mut self.state;
        s.ctrl &= !1;
        self.registers.complete(s.ctrl, s.status & 0x8000 != 0)
    }
    fn exchange(&mut self, desc: u32, n: usize) {
        let s = &mut self.state;
        let port = desc as usize & 3;
        let m = length(desc >> 18);
        let mut reply = [255; 512];
        // RECV1 reports missing replies per transfer, starting at
        // bit 16. A poll can address both controllers in one queue.
        if s.slot == 0 {
            s.status = 0x1100;
        }
        let physical = port & 1;
        let selected = self.taps.pad[physical] as usize;
        let (pad, pressure, buttons) = if selected == 0 {
            (
                &mut s.pads[physical],
                &mut s.pressure[physical],
                s.buttons[physical],
            )
        } else {
            let i = physical * 3 + selected - 1;
            (
                &mut self.taps.pads[i],
                &mut self.taps.pressure[i],
                self.taps.buttons[i],
            )
        };
        if s.tx[0] == 1
            && port < 2
            && let Some(pad) = pad
        {
            let cfg = pad.config();
            pad.release();
            for (x, y) in s.tx[..n].iter().zip(&mut reply) {
                match pad.exchange(*x) {
                    Ok(Some((byte, _))) => *y = byte,
                    Ok(None) => break,
                    Err(_) => {
                        // A rejected command ends the exchange. Its
                        // parameters cannot start another command.
                        emu_common::probe::gap("SIO2-pad-command", s.tx[1].into());
                        break;
                    }
                }
            }
            let command = s.tx[..n].get(1).copied();
            if cfg && let Some(cmd) = command {
                match cmd {
                    0x45 => reply[3] = 3,
                    // Pressure sensor reference setup, one button per
                    // command. Drivers repeat it until acknowledged.
                    0x40 => reply[3..9].copy_from_slice(&[0, 0, 2, 0, 0, 0x5a]),
                    // Query Masked Mode reports no analog data while
                    // a DualShock 2 is configured for digital polls.
                    0x41 if pad.analog() => reply[3..9].copy_from_slice(&[255, 255, 3, 0, 0, 0x5a]),
                    0x41 => reply[3..9].fill(0),
                    0x49..=0x4b | 0x4e => emu_common::probe::gap("SIO2-pad-command", cmd.into()),
                    0x4f if n >= 6 => {
                        *pressure = s.tx[5] & 3 != 0;
                        reply[8] = 0x5a
                    }
                    _ => (),
                }
            }
            if !cfg && command == Some(0x42) && pad.analog() && *pressure {
                reply[1] = 0x79;
                for (j, bit) in [5, 7, 4, 6, 12, 13, 14, 15, 10, 11, 8, 9]
                    .into_iter()
                    .enumerate()
                {
                    reply[9 + j] = if buttons & (1 << bit) != 0 { 255 } else { 0 }
                }
            }
        } else if s.tx[0] == 0x21 {
            if !self.taps.exchange(port, &s.tx[..n], &mut reply) {
                s.status |= 0xc000 | (1 << (16 + s.slot));
            }
        } else if s.tx[0] == 0x81 && physical == 0 && self.taps.card[0] == 0 {
            // Ports 2/3 select the memory card sockets of pads 0/1.
            card_command(self.card.as_mut_slice(), s, n, &mut reply[..m])
        } else {
            if !matches!(s.tx[0], 1 | 0x81) {
                emu_common::probe::gap("SIO2-device", s.tx[0].into());
            }
            s.status |= 0xc000 | (1 << (16 + s.slot))
        }
        // ps2-debug: pad and memory card transfers.
        if super::debug_env("OBELISK_PS2_PAD") && s.tx[0] != 0x81
            || super::debug_env("OBELISK_PS2_CARD") && s.tx[0] != 1
        {
            eprintln!(
                "SIO2 port={port} desc={desc:#x} tx={:02x?} rx={:02x?}",
                &s.tx[..n],
                &reply[..m]
            );
        }
        for b in &reply[..m] {
            s.rx[(s.head + s.len) % 1024] = *b;
            s.len += 1
        }
    }
}
fn ecc(block: &[u8]) -> [u8; 3] {
    let mut e = [0x77, 0x7f, 0x7f];
    for (i, b) in block.iter().enumerate() {
        for (bit, parity) in [0x07, 0x16, 0x25, 0x34, 0x43, 0x52, 0x61, 0x70]
            .into_iter()
            .enumerate()
        {
            if b & (1 << bit) != 0 {
                e[0] ^= parity
            }
        }
        if b.count_ones() & 1 != 0 {
            e[1] ^= (!i as u8) & 127;
            e[2] ^= i as u8
        }
    }
    e
}
fn card_command(card: &mut [u8], s: &mut Protocol, tx_len: usize, out: &mut [u8]) {
    if out.len() < 4 || tx_len < 2 {
        return;
    }
    let cmd = s.tx[1];
    let n = out.len();
    out[n - 2] = 0x2b;
    out[n - 1] = s.term;
    match cmd {
        0x21..=0x23 if tx_len >= 7 => {
            let page = u32::from_le_bytes(s.tx[2..6].try_into().unwrap()) as usize;
            if page < 16384 && s.tx[2..7].iter().fold(0, |a, x| a ^ x) == 0 {
                s.cursor = page * 528
            } else {
                out[n - 2] = 0x66
            }
        }
        0x26 if n >= 13 => {
            out[2] = 0x2b;
            out[3..11].copy_from_slice(&[0, 2, 16, 0, 0, 64, 0, 0]);
            out[11] = 0x52
        }
        // MagicGate subcommands that read a block from the card answer
        // with ACK, eight bytes and their XOR. Without keys the card's
        // blocks are zero, consistent with the drive's authentication
        // replies, so the console accepts the exchange.
        0xf0 if tx_len >= 3 && n == 14 && matches!(s.tx[2], 1 | 2 | 4 | 0x0f | 0x11 | 0x13) => {
            out[3] = 0x2b;
            out[4..13].fill(0)
        }
        0x27 if tx_len >= 3 => s.term = s.tx[2],
        0x28 if n >= 5 => {
            out[2] = 0x2b;
            // The query returns the selected terminator, then a fixed
            // 55h even if the last set-terminator command changed it.
            out[3] = s.term;
            out[4] = 0x55
        }
        0x42 | 0x43 if tx_len >= 3 => {
            let len = s.tx[2] as usize;
            if n < len + 6
                || cmd == 0x42
                    && (tx_len < len + 4 || s.tx[3..4 + len].iter().fold(0, |a, b| a ^ b) != 0)
            {
                out[n - 2] = 0x66;
                return;
            }
            out[3] = 0x2b;
            let mut check = 0;
            for i in 0..len {
                let base = s.cursor / 528 * 512;
                let off = s.cursor % 528;
                let b = if cmd == 0x42 {
                    if off < 512 {
                        card[base + off] = s.tx[3 + i]
                    }
                    s.tx[3 + i]
                } else if off < 512 {
                    card[base + off]
                } else if off < 524 {
                    let at = base + (off - 512) / 3 * 128;
                    ecc(&card[at..at + 128])[(off - 512) % 3]
                } else {
                    0
                };
                check ^= b;
                if cmd == 0x43 {
                    out[4 + i] = b
                }
                s.cursor = (s.cursor + 1) % (16384 * 528)
            }
            out[4 + len] = check;
            out[5 + len] = s.term
        }
        0x82 => {
            let block = s.cursor / 528 / 16 * 8192;
            card[block..block + 8192].fill(255)
        }
        // Commands for which the default ACK and terminator suffice.
        0x11 | 0x12 | 0x81 => (),
        _ => emu_common::probe::gap("SIO2-card-command", cmd.into()),
    }
}

fn format(data: &mut [u8]) {
    data.fill(255);
    data[..1024].fill(0);
    let header = b"Sony PS2 Memory Card Format 1.2.0.0";
    data[..header.len()].copy_from_slice(header);
    for (at, x) in [(40, 512u16), (42, 2), (44, 16)] {
        data[at..at + 2].copy_from_slice(&x.to_le_bytes())
    }
    let put = |d: &mut [u8], at: usize, n: u32| d[at..at + 4].copy_from_slice(&n.to_le_bytes());
    for (at, n) in [
        (48, 8192),
        (52, 41),
        (56, 8135),
        (60, 0),
        (64, 1023),
        (68, 1022),
        (80, 8),
    ] {
        put(data, at, n)
    }
    data[208..336].fill(255);
    data[336] = 2;
    data[337] = 0x2b;
    for i in 0..32 {
        put(data, 8192 + 4 * i, 9 + i as u32)
    }
    for i in 0..8192 {
        put(
            data,
            9216 + i * 4,
            if i == 0 { u32::MAX } else { 0x7fffffff },
        )
    }
    for i in 0..2 {
        let page = &mut data[41 * 1024 + 512 * i..][..512];
        page.fill(0);
        put(page, 0, if i == 0 { 0x8427 } else { 0xa426 });
        put(page, 4, if i == 0 { 2 } else { 0 });
        page[64..65 + i].fill(b'.');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange<const N: usize>(s: &mut Sio2, tx: &[u8]) -> [u8; N] {
        s.write(0x68, 0x3bc);
        let port = if tx[0] == 0x81 { 2 } else { 0 };
        s.write(0, port | ((tx.len() as u32) << 8) | ((N as u32) << 18));
        for &b in tx {
            s.write(0x60, b as u32);
        }
        assert!(s.write(0x68, 0x3bd));
        core::array::from_fn(|_| s.read(0x64) as u8)
    }

    #[test]
    fn masked_mode_query_tracks_the_current_analog_mode() {
        let mut s = Sio2::new().unwrap();
        s.input(0, Some(Controller::DualShock { analog: true }), 0, [128; 4]);
        exchange::<9>(&mut s, &[1, 0x43, 0, 1, 0, 0, 0, 0, 0]);
        let query = [1, 0x41, 0, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a];
        let analog = [255, 0xf3, 0x5a, 255, 255, 3, 0, 0, 0x5a];
        assert_eq!(exchange::<9>(&mut s, &query), analog);
        exchange::<9>(&mut s, &[1, 0x44, 0, 0, 3, 0, 0, 0, 0]);
        assert_eq!(
            exchange::<9>(&mut s, &query),
            [255, 0xf3, 0x5a, 0, 0, 0, 0, 0, 0]
        );
        exchange::<9>(&mut s, &[1, 0x44, 0, 1, 3, 0, 0, 0, 0]);
        assert_eq!(exchange::<9>(&mut s, &query), analog);
        // A short transfer must not replay the previous query.
        assert_eq!(exchange::<9>(&mut s, &[1]), [255; 9]);
    }

    #[test]
    fn rejected_pad_command_cannot_use_its_payload_as_a_second_command() {
        let mut s = Sio2::new().unwrap();
        s.input(0, Some(Controller::DualShock { analog: true }), 0, [128; 4]);
        let bad = [1, 0xee, 0x43, 0, 1, 0, 0, 0, 0, 0];
        assert_eq!(exchange::<10>(&mut s, &bad), [255; 10]);
        assert_eq!(
            exchange::<9>(&mut s, &[1, 0x42, 0, 0, 0, 0, 0, 0, 0])[1],
            0x73
        );
    }

    #[test]
    fn reused_dualshock_motor_map_and_pressure_bytes() {
        let mut s = Sio2::new().unwrap();
        s.input(
            0,
            Some(Controller::DualShock { analog: true }),
            1 << 14,
            [17, 25, 31, 96],
        );
        exchange::<9>(&mut s, &[1, 0x43, 0, 1, 0, 0, 0, 0, 0]);
        exchange::<9>(&mut s, &[1, 0x4d, 0, 0, 1, 255, 255, 255, 255]);
        exchange::<9>(&mut s, &[1, 0x4f, 0, 255, 255, 3, 0, 0, 0]);
        exchange::<9>(&mut s, &[1, 0x43, 0, 0, 0, 0, 0, 0, 0]);
        let reply = exchange::<21>(&mut s, &[1, 0x42, 0, 1, 73, 0, 0, 0, 0]);
        assert_eq!(&reply[..3], &[255, 0x79, 0x5a]);
        assert_eq!(&reply[5..9], &[17, 25, 31, 96]);
        assert_eq!(reply[15], 255);
        assert_eq!(reply[14], 0);
        assert_eq!(
            s.rumble(0),
            Rumble {
                small: true,
                large: 73
            }
        );
    }

    #[test]
    fn missing_pad_errors_follow_the_transfer_slot_and_reset_each_queue() {
        let mut s = Sio2::new().unwrap();
        s.input(0, Some(Controller::Digital), 1 << 14, [128; 4]);
        for (ports, errors) in [([0, 1], 2), ([1, 0], 1), ([1, 1], 3), ([0, 0], 0)] {
            s.write(0x68, 0x3bc);
            for (i, port) in ports.into_iter().enumerate() {
                s.write(i * 4, 0x140540 | port);
            }
            for _ in ports {
                for byte in [1, 0x42, 0, 0, 0] {
                    s.write(0x60, byte);
                }
            }
            assert!(s.write(0x68, 0x3bd));
            assert_eq!(s.read(0x6c) >> 16, errors);
            for port in ports {
                let reply: [u8; 5] = core::array::from_fn(|_| s.read(0x64) as u8);
                assert_eq!(
                    reply,
                    if port == 0 {
                        [255, 0x41, 0x5a, 255, 0xbf]
                    } else {
                        [255; 5]
                    }
                );
            }
        }
    }

    #[test]
    fn pressure_reference_setup_is_acknowledged_per_button() {
        let mut s = Sio2::new().unwrap();
        s.input(0, Some(Controller::DualShock { analog: true }), 0, [128; 4]);
        exchange::<9>(&mut s, &[1, 0x43, 0, 1, 0, 0, 0, 0, 0]);
        for button in 0..12 {
            let reply = exchange::<9>(&mut s, &[1, 0x40, 0, button, 2, 0, 0, 0, 0]);
            assert_eq!(&reply[1..], &[0xf3, 0x5a, 0, 0, 2, 0, 0, 0x5a]);
        }
    }

    #[test]
    fn magicgate_block_reads_carry_their_checksum() {
        let mut s = Sio2::new().unwrap();
        for sub in [1, 2, 4, 0x0f, 0x11, 0x13] {
            let mut tx = [0; 14];
            tx[..3].copy_from_slice(&[0x81, 0xf0, sub]);
            let reply = exchange::<14>(&mut s, &tx);
            assert_eq!(reply[3], 0x2b, "subcommand {sub:#x}");
            assert_eq!(reply[4..12].iter().fold(0, |a, b| a ^ b), reply[12]);
            assert_eq!(reply[13], 0x55);
        }
        // Blocks the console sends, and the steps without data, only end
        // with ACK and the terminator.
        let reply = exchange::<14>(&mut s, &[0x81, 0xf0, 6, 1, 2, 3, 4, 5, 6, 7, 8, 8, 0, 0]);
        assert_eq!(&reply[12..], &[0x2b, 0x55]);
        assert_eq!(
            &exchange::<5>(&mut s, &[0x81, 0xf0, 0, 0, 0])[3..],
            &[0x2b, 0x55]
        );
    }

    #[test]
    fn card_terminator_read_has_a_fixed_trailer_and_keeps_the_selected_value() {
        let mut s = Sio2::new().unwrap();
        // PS2tek, SIO2 PS2 Memcards, commands 27h and 28h.
        let set = exchange::<5>(&mut s, &[0x81, 0x27, 0x5a, 0, 0]);
        assert_eq!(&set[3..], &[0x2b, 0x55]);
        let query = exchange::<5>(&mut s, &[0x81, 0x28, 0, 0, 0]);
        assert_eq!(&query[2..], &[0x2b, 0x5a, 0x55]);
        let probe = exchange::<4>(&mut s, &[0x81, 0x11, 0, 0]);
        assert_eq!(&probe[2..], &[0x2b, 0x5a]);
        let set = exchange::<5>(&mut s, &[0x81, 0x27, 0x66, 0, 0]);
        assert_eq!(&set[3..], &[0x2b, 0x5a]);
        s.reset();
        let query = exchange::<5>(&mut s, &[0x81, 0x28, 0, 0, 0]);
        assert_eq!(&query[2..], &[0x2b, 0x55, 0x55]);
    }

    #[test]
    fn short_set_terminator_never_reuses_a_previous_byte() {
        let mut s = Sio2::new().unwrap();
        exchange::<5>(&mut s, &[0x81, 0x27, 0x5a, 0, 0]);
        exchange::<5>(&mut s, &[0x81, 0x28, 0, 0, 0]);
        exchange::<5>(&mut s, &[0x81, 0x27]);
        let probe = exchange::<4>(&mut s, &[0x81, 0x11, 0, 0]);
        assert_eq!(&probe[2..], &[0x2b, 0x5a]);
    }

    #[test]
    fn card_checksums_spare_and_persistence() {
        let mut s = Sio2::new().unwrap();
        let address = [0x81, 0x22, 99, 0, 0, 0, 99];
        exchange::<9>(&mut s, &address);
        let bad = exchange::<7>(&mut s, &[0x81, 0x42, 1, 1, 2]);
        assert_eq!(bad[5], 0x66);
        exchange::<7>(&mut s, &[0x81, 0x42, 1, 1, 1]);
        s.reset();
        exchange::<9>(&mut s, &address);
        assert_eq!(exchange::<7>(&mut s, &[0x81, 0x43, 1])[4], 1);
        s.state.cursor = 99 * 528 + 512;
        let spare = exchange::<22>(&mut s, &[0x81, 0x43, 16]);
        assert_eq!(&spare[4..7], &ecc(&s.card.as_slice()[99 * 512..][..128]));
        assert_eq!(&spare[7..10], &[0x77, 0x7f, 0x7f]);
        assert_eq!(spare[4..21].iter().fold(0, |a, b| a ^ b), 0);
    }
}

#[cfg(test)]
mod multitap_tests {
    use super::*;

    fn exchange<const N: usize>(s: &mut Sio2, port: u32, data: [u8; N]) -> [u8; N] {
        s.write(0x68, 0x3bc);
        s.write(0, 0x40 | port | (N as u32) << 8 | (N as u32) << 18);
        for b in data {
            s.write(0x60, b.into());
        }
        assert!(s.write(0x68, 0x3bd));
        core::array::from_fn(|_| s.read(0x64) as u8)
    }

    #[test]
    fn multitap_opens_only_for_extra_controllers_and_routes_each_pad() {
        let mut s = Sio2::new().unwrap();
        let ports = [[0, 2, 3, 4], [1, 5, 6, 7]];
        for port in 0..2 {
            s.input(port, Some(Controller::Digital), 1 << (port + 8), [128; 4]);
        }
        let count = [0x21, 0x12, 0, 0, 0, 0];
        let poll = [1, 0x42, 0, 0, 0];
        assert_eq!(exchange(&mut s, 0, count), [255; 6]);
        for port in 2..8 {
            s.input(port, Some(Controller::Digital), 1 << (port + 8), [128; 4]);
        }
        for (port, inputs) in ports.into_iter().enumerate() {
            let p = port as u32;
            assert_eq!(exchange(&mut s, p, count)[3], 4);
            for (i, input) in inputs.into_iter().enumerate() {
                let select = [0x21, 0x21, i as u8, 0, 0, 0, 0];
                assert_eq!(exchange(&mut s, p, select)[5], i as u8);
                assert_eq!(exchange(&mut s, p, poll)[4], 255 ^ (1 << input));
            }
        }
        s.input(4, None, 0, [128; 4]);
        assert_eq!(exchange(&mut s, 0, poll), [255; 5]);
        assert_ne!(s.read(0x6c) & 0x10000, 0);
        assert_eq!(exchange(&mut s, 1, poll)[4], 0x7f);
        for port in 2..5 {
            s.input(port, None, 0, [128; 4]);
        }
        assert_eq!(exchange(&mut s, 0, count), [255; 6]);
        assert_eq!(exchange(&mut s, 0, poll)[4], 0xfe);
    }

    #[test]
    fn multitap_selection_and_analog_input_roundtrip() {
        use emu_common::state::{State, Stream};
        let mut first = Sio2::new().unwrap();
        first.input(
            7,
            Some(Controller::DualShock { analog: true }),
            0x4000,
            [9, 8, 7, 6],
        );
        exchange(&mut first, 1, [0x21, 0x21, 3, 0, 0, 0, 0]);
        let mut bytes = [0u8; 1024];
        first.taps.state(&mut Stream::Write(&mut bytes)).unwrap();
        let mut loaded = Sio2::new().unwrap();
        loaded.taps.state(&mut Stream::Read(&bytes)).unwrap();
        let poll = [1, 0x42, 0, 0, 0, 0, 0, 0, 0];
        let result = exchange(&mut loaded, 1, poll);
        assert_eq!(result, exchange(&mut first, 1, poll));
        assert_eq!(&result[4..], &[0xbf, 9, 8, 7, 6]);
        assert_eq!(exchange(&mut loaded, 1, [0x21, 0x21, 2, 0, 0, 0, 0])[5], 2);
        assert_eq!(exchange(&mut loaded, 1, poll), [255; 9]);
    }

    #[test]
    fn multitap_card_and_pad_selection_are_independent_and_invalid_slots_fail() {
        let mut s = Sio2::new().unwrap();
        s.input(2, Some(Controller::Digital), 0x10, [128; 4]);
        let poll = [1, 0x42, 0, 0, 0];
        assert_eq!(exchange(&mut s, 0, [0x21, 0x21, 1, 0, 0, 0, 0])[5], 1);
        assert_eq!(exchange(&mut s, 2, [0x21, 0x13, 0, 0, 0, 0])[3], 4);
        assert_eq!(exchange(&mut s, 2, [0x21, 0x22, 3, 0, 0, 0, 0])[5], 3);
        assert_eq!(exchange(&mut s, 0, [0x21, 0x21, 4, 0, 0, 0, 0])[5], 0x66);
        assert_eq!(exchange(&mut s, 0, poll)[3], 0xef);
        let card = [0x81, 0x11, 0, 0];
        assert_eq!(exchange(&mut s, 2, card), [255; 4]);
        assert_eq!(exchange(&mut s, 2, [0x21, 0x22, 0, 0, 0, 0, 0])[5], 0);
        assert_ne!(exchange(&mut s, 2, card), [255; 4]);
    }
}
