//! The GP0 command FIFO and the framer that validates words as they enter it.

use cpu_r3000a::BusFault;

use super::{X_MASK, Y_MASK, extent};

/// Words the GP0 FIFO holds. The SCPH-5501 gpu-fifo and gputime 13GFF runs
/// reported it full after 9 to 12 queued words, depending on the words; that
/// threshold is not modeled. A word written to a full FIFO is refused.
pub(super) const CAPACITY: usize = 16;

/// Words written to GP0 that the GPU has not yet taken.
#[derive(Clone, Default)]
pub(super) struct Fifo {
    words: [u32; CAPACITY],
    head: u8,
    len: u8,
}

impl Fifo {
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn free(&self) -> u32 {
        (CAPACITY - usize::from(self.len)) as u32
    }

    pub(super) fn is_full(&self) -> bool {
        usize::from(self.len) == CAPACITY
    }

    pub(super) fn front(&self) -> Option<u32> {
        (self.len != 0).then(|| self.words[usize::from(self.head)])
    }

    pub(super) fn push(&mut self, word: u32) {
        debug_assert!(!self.is_full());
        let tail = (usize::from(self.head) + usize::from(self.len)) % CAPACITY;
        self.words[tail] = word;
        self.len += 1;
    }

    pub(super) fn pop(&mut self) -> Option<u32> {
        let word = self.front()?;
        self.head = ((usize::from(self.head) + 1) % CAPACITY) as u8;
        self.len -= 1;
        Some(word)
    }

    pub(super) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

/// What follows the last parameter word of a fixed-length packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub(super) enum Then {
    #[default]
    Command,
    Polyline {
        shaded: bool,
    },
    /// The word is the transfer size; its data words follow.
    Upload,
    Readback,
}

/// Packet boundaries at the tail of the GP0 stream, so that an unsupported
/// command or a word behind a VRAM readback is refused by the store that
/// writes it, not later when the GPU reaches it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Framer {
    /// The next word is a command word.
    #[default]
    Command,
    /// `left` parameter words remain, then `then`.
    Fixed { left: u16, then: Then },
    /// After a polyline's first segment: `vertex` is set between a Gouraud
    /// vertex's color word and its position, where no terminator is decoded.
    Polyline { shaded: bool, vertex: bool },
    /// Image data words still to come.
    Upload { left: u32 },
    /// A readback header is queued or running. GP0 takes no words until
    /// the GPU has sent the last one.
    Readback,
}

impl Framer {
    /// Accepts the next GP0 word or refuses it without changing state.
    pub(super) fn push(&mut self, word: u32) -> Result<(), BusFault> {
        *self = match *self {
            Self::Command => Self::command(word)?,
            Self::Fixed { left: 1, then } => then.after(word),
            Self::Fixed { left, then } => Self::Fixed {
                left: left - 1,
                then,
            },
            Self::Polyline { vertex: false, .. } if word & 0xf000_f000 == 0x5000_5000 => {
                Self::Command
            }
            Self::Polyline { shaded, vertex } => Self::Polyline {
                shaded,
                vertex: shaded && !vertex,
            },
            Self::Upload { left: 1 } => Self::Command,
            Self::Upload { left } => Self::Upload { left: left - 1 },
            Self::Readback => return Err(BusFault::Unsupported),
        };
        Ok(())
    }

    fn command(word: u32) -> Result<Self, BusFault> {
        let op = (word >> 24) as u8;
        let textured = u16::from(op & 4 != 0);
        let shaded = op & 0x10 != 0;
        let (words, then) = match op {
            0x00 | 0x01 | 0x04..=0x1f | 0xe0..=0xef => return Ok(Self::Command),
            0x02 => (2, Then::Command),
            0x20..=0x3f => {
                let vertices = 3 + u16::from(op & 8 != 0);
                (
                    vertices * (1 + textured) + (vertices - 1) * u16::from(shaded),
                    Then::Command,
                )
            }
            0x40..=0x5f => (
                2 + u16::from(shaded),
                if op & 8 != 0 {
                    Then::Polyline { shaded }
                } else {
                    Then::Command
                },
            ),
            0x60..=0x7f => (1 + textured + u16::from(op & 0x18 == 0), Then::Command),
            0x80..=0x9f => (3, Then::Command),
            0xa0..=0xbf => (2, Then::Upload),
            0xc0..=0xdf => (2, Then::Readback),
            _ => return Err(BusFault::Unsupported),
        };
        Ok(Self::Fixed { left: words, then })
    }
}

impl Then {
    fn after(self, word: u32) -> Framer {
        match self {
            Self::Command => Framer::Command,
            Self::Polyline { shaded } => Framer::Polyline {
                shaded,
                vertex: false,
            },
            Self::Upload => {
                let pixels = extent(word & 0xffff, X_MASK) * extent(word >> 16, Y_MASK);
                Framer::Upload {
                    left: pixels.div_ceil(2) as u32,
                }
            }
            Self::Readback => Framer::Readback,
        }
    }
}

emu_common::state_fields!(
    Fifo,
    words, head, len;
    |s| usize::from(s.head) < CAPACITY && usize::from(s.len) <= CAPACITY
);

emu_common::state_enum!(Then, 0 => Command, 1 => Polyline {shaded}, 2 => Upload, 3 => Readback);

emu_common::state_enum!(Framer, 0 => Command, 1 => Fixed {left,then}, 2 => Polyline {shaded,vertex}, 3 => Upload {left}, 4 => Readback);
