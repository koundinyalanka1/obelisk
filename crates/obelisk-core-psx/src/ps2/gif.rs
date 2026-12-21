//! One in-flight GIF packet owns the GS input until its EOP tag completes.
use gpu_hal::gs::Reference;

// PATH3 can accept DMA while masked. Only delivery to the GS waits
// for the mask to clear and the current GIF packet to finish.
#[derive(Default)]
pub(super) struct Path3 {
    data: [u128; 16],
    head: u8,
    len: u8,
}
emu_common::state_fields!(Path3, data, head, len; |f| f.head < 16 && f.len <= 16);

#[derive(Default)]
pub(super) struct Gif {
    // Serialized at the end of the machine state for snapshot migration.
    pub fifo: Path3,
    pub mode: u32,
    pub mask: bool,
    pub stopped: bool,
    path: u8,
    tag: u128,
    left: u32,
    index: u32,
    q: u32,
}
emu_common::state_fields!(Gif,mode,mask,stopped,path,tag,left,index,q; |g|g.path<=3&&g.index<16&&g.left<=32767*16);

impl Gif {
    pub fn status(&self) -> u32 {
        self.mode & 5
            | u32::from(self.mask) << 1
            | u32::from(self.stopped) << 3
            | u32::from(self.fifo.len != 0 && self.path != 3) << 6
            | (self.path as u32) << 10
            | u32::from(self.fifo.len) << 24
    }
    pub fn full(&self) -> bool {
        self.fifo.len == 16
    }
    pub fn enqueue(&mut self, word: u128) -> bool {
        if self.full() {
            return false;
        }
        self.fifo.data[usize::from((self.fifo.head + self.fifo.len) & 15)] = word;
        self.fifo.len += 1;
        true
    }
    pub fn can_drain(&self) -> bool {
        self.fifo.len != 0 && self.ready(3)
    }
    // Stay within one GIF tag. A packed A+D write can change CSR
    // or SIGLBLID synchronously, even if no GS interrupt is enabled.
    pub fn local_words(&self, path: u8, limit: u32, address: impl Fn(u32) -> Option<u8>) -> u32 {
        if self.path != path || self.stopped {
            return 0;
        }
        let mode = self.tag >> 58 & 3;
        // REGLIST consumes two 64-bit register values per quadword.
        let remaining = self.left.saturating_sub(1);
        let count = limit.min(if mode == 1 { remaining / 2 } else { remaining });
        if mode == 0 {
            let n = self.nreg();
            let mut index = self.index;
            if index >= n {
                return 0;
            }
            for i in 0..count {
                if self.tag >> (64 + 4 * index) & 15 == 14
                    && matches!(address(i), None | Some(0x60..=0x62))
                {
                    return i;
                }
                index = if index + 1 == n { 0 } else { index + 1 };
            }
        }
        count
    }
    pub fn path3_words(&self, limit: u32) -> u32 {
        if self.fifo.len == 0 {
            return 0;
        }
        self.local_words(3, limit, |i| {
            // A short FIFO can refill from DMA during this grant.
            // Defer unknown A+D writes to a single transfer.
            if i >= u32::from(self.fifo.len) {
                return None;
            }
            let slot = (self.fifo.head as usize + i as usize) & 15;
            Some((self.fifo.data[slot] >> 64) as u8 & 127)
        })
    }
    pub fn path1_local(&self, ticks: u32) -> bool {
        // A running microprogram may replace PATH1 data until the
        // instant it is read. Treat every packed A+D as a boundary.
        self.tag >> 59 & 1 == 0 && self.local_words(1, ticks, |_| None) == ticks
    }
    pub fn flush_pending(&self, all: bool) -> bool {
        // Masked data in the FIFO cannot request PATH3 until unmasked.
        // An in-flight packet retains ownership through its EOP.
        matches!(self.path, 1 | 2)
            || all && (self.path == 3 || self.fifo.len != 0 && !self.mask && self.mode & 1 == 0)
    }
    pub fn drain_one(&mut self, gs: &mut Reference) {
        if self.can_drain() {
            let word = self.fifo.data[usize::from(self.fifo.head)];
            self.fifo.head = (self.fifo.head + 1) & 15;
            self.fifo.len -= 1;
            self.push(gs, 3, word);
        }
    }
    pub fn ready(&self, path: u8) -> bool {
        !self.stopped
            && (self.path == path
                || self.path == 0 && (path != 3 || !self.mask && self.mode & 1 == 0))
    }
    /// Returns true at the end of the packet, including zero-loop EOP tags.
    pub fn push(&mut self, gs: &mut Reference, path: u8, word: u128) -> bool {
        if !self.ready(path) {
            return false;
        }
        self.path = path;
        if self.left == 0 {
            self.tag = word;
            self.index = 0;
            self.q = 0x3f800000;
            let mode = word >> 58 & 3;
            if word >> 46 & 1 != 0 && mode == 0 {
                gs.reg(0, (word >> 47) as u64 & 2047)
            }
            self.left = (word as u32 & 32767) * if mode >= 2 { 1 } else { self.nreg() };
        } else {
            match self.tag >> 58 & 3 {
                0 => {
                    let reg = self.descriptor();
                    let [a, b, c, d] = core::array::from_fn(|n| (word >> (32 * n)) as u32 as u64);
                    match reg {
                        0 => gs.reg(0, a & 2047),
                        1 => gs.reg(
                            1,
                            a & 255
                                | (b & 255) << 8
                                | (c & 255) << 16
                                | (d & 255) << 24
                                | (self.q as u64) << 32,
                        ),
                        2 => {
                            self.q = c as u32;
                            gs.reg(2, word as u64)
                        }
                        3 => gs.reg(3, a & 16383 | (b & 16383) << 16),
                        4 | 5 | 12 | 13 => {
                            let z = if reg & 1 != 0 {
                                c
                            } else {
                                (c >> 4) & 0xffffff | ((d >> 4) & 255) << 24
                            };
                            gs.reg(
                                reg | if d & 0x8000 != 0 { 8 } else { 0 },
                                a & 65535 | (b & 65535) << 16 | z << 32,
                            )
                        }
                        10 => gs.reg(10, (d >> 4) << 56),
                        14 => gs.reg(c as usize & 127, word as u64),
                        15 => (),
                        _ => gs.reg(reg, word as u64),
                    }
                    self.left -= 1;
                }
                1 => {
                    for v in [word as u64, (word >> 64) as u64] {
                        let reg = self.descriptor();
                        if reg < 14 {
                            gs.reg(reg, v)
                        }
                        self.left -= 1;
                        if self.left == 0 {
                            break;
                        }
                    }
                }
                _ => {
                    gs.upload(word as u64);
                    gs.upload((word >> 64) as u64);
                    self.left -= 1
                }
            }
        }
        if self.left == 0 && self.tag & 0x8000 != 0 {
            self.path = 0;
            true
        } else {
            false
        }
    }
    fn descriptor(&mut self) -> usize {
        let reg = (self.tag >> (64 + self.index * 4)) as usize & 15;
        self.index = (self.index + 1) % self.nreg();
        reg
    }
    fn nreg(&self) -> u32 {
        let n = (self.tag >> 60) as u32 & 15;
        if n == 0 { 16 } else { n }
    }
}
