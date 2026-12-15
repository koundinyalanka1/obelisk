//! A Sony memory card on SIO0, address `81h`.
//!
//! Commands, replies, the FLAG byte, the checksum and the read delay follow
//! psx-spx (<https://psx-spx.consoledev.net/controllersandmemorycards/>);
//! a new card is formatted as its "Memory Card Data Format" section
//! describes. What it leaves open is refused.

use super::{ACK_DELAY, Reply, Unsupported};
use emu_common::PageRam;

#[cfg(test)]
mod tests;

/// 1,024 sectors of 128 bytes.
pub const CARD_SIZE: usize = 128 * 1024;
const SECTOR: usize = 128;
const SECTORS: u16 = (CARD_SIZE / SECTOR) as u16;

/// After the seventh byte of a read, a Sony card pulls /ACK low about
/// 31,000 clocks later than usual (psx-spx).
pub(crate) const READ_DELAY: u32 = 31_000;

/// FLAG bit 3: no write since the card was inserted.
const FLAG_NEW: u8 = 1 << 3;

const READ: u8 = 0x52;
const WRITE: u8 = 0x57;
const GET_ID: u8 = 0x53;

const END_GOOD: u8 = 0x47;
const END_BAD_CHECKSUM: u8 = 0x4e;
const END_BAD_SECTOR: u8 = 0xff;

pub(crate) struct Card {
    image: PageRam<CARD_SIZE>,
    flag: u8,
    /// Bytes exchanged since /CS fell; `None` while the card is silent.
    step: Option<u8>,
    command: u8,
    sector: u16,
    /// MSB xor LSB xor the data so far; for a write, also the checksum
    /// received, so a good one leaves zero.
    checksum: u8,
    /// The byte received last, which a write echoes.
    previous: u8,
    /// A sector being written; it reaches the image whole at the end byte.
    data: [u8; SECTOR],
}

impl Card {
    /// A freshly inserted, formatted, empty card.
    pub(crate) fn new() -> Option<Self> {
        let mut image = PageRam::<CARD_SIZE>::new()?;
        format(image.as_mut_slice());
        Some(Self {
            image,
            flag: FLAG_NEW,
            step: Some(0),
            command: 0,
            sector: 0,
            checksum: 0,
            previous: 0,
            data: [0; SECTOR],
        })
    }

    pub(crate) fn image_ptr(&mut self) -> *mut u8 {
        self.image.as_mut_ptr()
    }

    /// /CS rose: the next byte is an address again.
    pub(crate) fn release(&mut self) {
        self.step = Some(0);
    }

    fn sector_bytes(&mut self) -> &mut [u8] {
        let start = usize::from(self.sector) * SECTOR;
        &mut self.image.as_mut_slice()[start..start + SECTOR]
    }

    /// The card's answer to `tx`; `None` while it is silent.
    pub(crate) fn exchange(&mut self, tx: u8) -> Result<Reply, Unsupported> {
        let Some(step) = self.step else {
            return Ok(None);
        };
        let ack = Some(ACK_DELAY);
        let previous = core::mem::replace(&mut self.previous, tx);
        let reply = match (step, self.command) {
            // Hi-Z while the card decodes its address.
            (0, _) if tx == 0x81 => (0xff, ack),
            (1, _) => {
                if !matches!(tx, READ | WRITE | GET_ID) {
                    return Err(Unsupported);
                }
                self.command = tx;
                (self.flag, ack)
            }
            (2, _) => (0x5a, ack),
            (3, _) => (0x5d, ack),
            (4, GET_ID) => (0x5c, ack),
            (5, GET_ID) => (0x5d, ack),
            (6, GET_ID) => (0x04, ack),
            (7 | 8, GET_ID) => (0x00, ack),
            (9, GET_ID) => (0x80, None),
            (4, _) => {
                self.sector = u16::from(tx) << 8;
                self.checksum = tx;
                (0x00, ack)
            }
            (5, _) => {
                self.sector |= u16::from(tx);
                self.checksum ^= tx;
                // psx-spx describes the Sony card's abort on a bad read
                // sector only loosely.
                if self.command == READ && self.sector >= SECTORS {
                    return Err(Unsupported);
                }
                (previous, ack)
            }
            (6, READ) => (0x5c, Some(ACK_DELAY + READ_DELAY)),
            (7, READ) => (0x5d, ack),
            (8, READ) => ((self.sector >> 8) as u8, ack),
            (9, READ) => (self.sector as u8, ack),
            (10..=137, READ) => {
                let index = usize::from(step - 10);
                let byte = self.sector_bytes()[index];
                self.checksum ^= byte;
                (byte, ack)
            }
            (138, READ) => (self.checksum, ack),
            (139, READ) => (END_GOOD, None),
            (6..=133, WRITE) => {
                self.data[usize::from(step - 6)] = tx;
                self.checksum ^= tx;
                (previous, ack)
            }
            (134, WRITE) => {
                self.checksum ^= tx;
                (previous, ack)
            }
            (135, WRITE) => (0x5c, ack),
            (136, WRITE) => (0x5d, ack),
            (137, WRITE) => (self.commit(), None),
            // Not addressed, or done: silent until /CS rises.
            _ => {
                self.step = None;
                return Ok(None);
            }
        };
        self.step = Some(step + 1);
        Ok(Some(reply))
    }

    /// Ends a write: the sector lands whole if it and the checksum are good.
    fn commit(&mut self) -> u8 {
        if self.sector >= SECTORS {
            return END_BAD_SECTOR;
        }
        if self.checksum != 0 {
            return END_BAD_CHECKSUM;
        }
        let data = self.data;
        self.sector_bytes().copy_from_slice(&data);
        self.flag &= !FLAG_NEW;
        END_GOOD
    }
}

/// Sets byte 7Fh of a 128-byte frame to the XOR of the bytes before it.
fn seal(frame: &mut [u8]) {
    frame[0x7f] = frame[..0x7f].iter().fold(0, |sum, byte| sum ^ byte);
}

/// Formats `image` as an empty card: block 0 holds the header, fifteen free
/// directory entries and an empty broken-sector list; blocks 1–15 are zero.
/// Frames 0–35 are what the SCPH-5501 shell writes when it formats a card;
/// frames 36–63, which it leaves alone, hold what psx-spx says cards usually
/// do.
pub(crate) fn format(image: &mut [u8]) {
    image.fill(0);
    let (block0, _) = image.split_at_mut(64 * SECTOR);
    let mut frames = block0.as_chunks_mut::<SECTOR>().0.iter_mut();
    let header = frames.next().unwrap();
    header[..2].copy_from_slice(b"MC");
    seal(header);
    for (n, frame) in frames.enumerate() {
        match n + 1 {
            // Free directory entries: no next block.
            1..=15 => {
                frame[0] = 0xa0;
                frame[8..10].fill(0xff);
                seal(frame);
            }
            // No broken sectors.
            16..=35 => {
                frame[..4].fill(0xff);
                frame[8..10].fill(0xff);
                seal(frame);
            }
            // Replacement data and unused frames.
            36..=62 => frame.fill(0xff),
            _ => {}
        }
    }
    // Frame 63, the write-test frame, repeats the header.
    block0.copy_within(..SECTOR, 63 * SECTOR);
}

emu_common::state_fields!(
    Card,
    image, flag, step, command, sector, checksum, previous, data;
    |s| s.step.unwrap_or(0) < 141 && !(s.command == READ && (6..138).contains(&s.step.unwrap_or(0)) && s.sector >= SECTORS)
);
