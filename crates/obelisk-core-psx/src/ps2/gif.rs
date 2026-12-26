//! One in-flight GIF packet owns the GS input until its EOP tag completes.
use emu_common::state::{InvalidState, Result, State, Stream};
use gpu_hal::gs::{Quad, Reference, Tag};

// PATH3 can accept DMA while masked. Only delivery to the GS waits
// for the mask to clear and the current GIF packet to finish.
#[derive(Default)]
pub(super) struct Path3 {
    data: [Quad; 16],
    head: u8,
    len: u8,
}
emu_common::state_fields!(Path3, data, head, len; |f| f.head < 16 && f.len <= 16);

/// Which path sends, and how much of its packet is left. The GS unpacks the
/// registers behind the tag on its own time.
#[derive(Default)]
pub(super) struct Gif {
    // Serialized at the end of the machine state for snapshot migration.
    pub fifo: Path3,
    pub mode: u32,
    pub mask: bool,
    pub stopped: bool,
    path: u8,
    tag: Tag,
    /// Registers, or quadwords of image data.
    left: u32,
}

impl Gif {
    /// Together with the packet that the GS is unpacking.
    pub fn state(&mut self, gs: &mut Reference, s: &mut Stream<'_>) -> Result {
        self.mode.state(s)?;
        self.mask.state(s)?;
        self.stopped.state(s)?;
        self.path.state(s)?;
        (self.tag, self.left) = gs.packet_state(s)?;
        if self.path > 3 {
            return Err(InvalidState);
        }
        Ok(())
    }
    /// Drop everything, as a reset by the EE does.
    pub fn reset(&mut self, gs: &mut Reference) {
        *self = Default::default();
        gs.drop_packet();
    }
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
        let slot = usize::from((self.fifo.head + self.fifo.len) & 15);
        self.fifo.data[slot] = word.to_le_bytes();
        self.fifo.len += 1;
        true
    }
    pub fn can_drain(&self) -> bool {
        self.fifo.len != 0 && self.ready(3)
    }
    pub fn queued(&self) -> u32 {
        u32::from(self.fifo.len)
    }
    /// Quadwords that a path can deliver before the last one of its GIF
    /// tag, and whether they are image data.
    pub fn words(&self, path: u8) -> (u32, bool) {
        if self.path != path || self.stopped {
            return (0, false);
        }
        (self.quads().saturating_sub(1), self.tag.mode() >= 2)
    }
    /// Quadwords up to the end of the tag.
    fn quads(&self) -> u32 {
        if self.tag.mode() == 1 {
            self.left.div_ceil(2)
        } else {
            self.left
        }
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
            self.stream(gs, 3, &word);
        }
    }
    /// As `count` rounds of drain_one and enqueue inside one GIF tag, with
    /// `read` returning up to so many quadwords of DMA data from an index on.
    pub fn stream_fifo<'a>(
        &mut self,
        gs: &mut Reference,
        count: u32,
        read: impl Fn(u32, u32) -> &'a [u8],
    ) {
        let (first, queued) = (u32::from(self.fifo.head), u32::from(self.fifo.len));
        // The first quadwords come from the FIFO, up to its last slot and then
        // from there on. Only the last ones stop in it.
        let drained = count.min(queued);
        let (slot, left) = (first as usize, drained as usize);
        let fifo = self.fifo.data;
        let part = left.min(16 - slot);
        self.stream(gs, 3, fifo[slot..slot + part].as_flattened());
        self.stream(gs, 3, fifo[..left - part].as_flattened());
        let direct = count - drained;
        let mut i = 0;
        while i < direct {
            let data = read(i, direct - i);
            self.stream(gs, 3, data);
            i += data.len() as u32 / 16;
        }
        // Leave it as single quadwords do, with what it held earlier.
        for i in count.saturating_sub(16)..count {
            let slot = (first + queued + i) & 15;
            self.fifo.data[slot as usize] = *read(i, 1).first_chunk().unwrap();
        }
        self.fifo.head = ((first + count) & 15) as u8;
        self.fifo.len = queued as u8;
    }
    pub fn ready(&self, path: u8) -> bool {
        !self.stopped
            && (self.path == path
                || self.path == 0 && (path != 3 || !self.mask && self.mode & 1 == 0))
    }
    /// Returns true at the end of the packet, including zero-loop EOP tags.
    pub fn push(&mut self, gs: &mut Reference, path: u8, word: u128) -> bool {
        self.stream(gs, path, &word.to_le_bytes())
    }
    /// Take whole quadwords, as long as the path may send. Returns whether
    /// the last of them ended a packet.
    pub fn stream(&mut self, gs: &mut Reference, path: u8, data: &[u8]) -> bool {
        self.send(gs, path, data.as_chunks().0, false).1
    }
    /// As stream, but only up to the first quadword that ends a packet or
    /// signals. Returns their number as well.
    pub fn stream_to_event(
        &mut self,
        gs: &mut Reference,
        path: u8,
        quads: &[Quad],
    ) -> (usize, bool) {
        self.send(gs, path, quads, true)
    }
    fn send(&mut self, gs: &mut Reference, path: u8, quads: &[Quad], stop: bool) -> (usize, bool) {
        let (mut n, mut ended, mut signals) = (0, false, false);
        while n < quads.len() && self.ready(path) && !(stop && (ended || signals)) {
            let count;
            (count, signals) = self.pass(gs, &quads[n..]);
            n += count;
            ended = self.left == 0 && self.tag.ends_packet();
            self.path = if ended { 0 } else { path };
        }
        gs.packet(&quads[..n]);
        (n, ended)
    }
    /// Count off a tag or quadwords behind it, up to one that signals. Only a
    /// PACKED one that names its register can do so.
    fn pass(&mut self, gs: &mut Reference, quads: &[Quad]) -> (usize, bool) {
        if self.left == 0 {
            self.tag = Tag(u128::from_le_bytes(quads[0]));
            self.left = self.tag.size();
            return (1, false);
        }
        let (mode, mut n) = (self.tag.mode(), quads.len().min(self.quads() as usize));
        let mut signals = false;
        if mode == 0 && self.tag.names_registers() {
            for (i, quad) in (1..).zip(&quads[..n]) {
                if let id @ 0x60..=0x62 = quad[8] & 127 {
                    let word = u128::from_le_bytes(*quad);
                    let left = self.left - (i as u32 - 1);
                    if self.tag.address(left, word) == Some(id.into()) {
                        gs.signal(id.into(), word as u64);
                        (n, signals) = (i, true);
                        break;
                    }
                }
            }
        }
        let registers = if mode == 1 { 2 } else { 1 } * n as u32;
        self.left = self.left.saturating_sub(registers);
        (n, signals)
    }
}

#[cfg(test)]
mod tests {
    use super::super::vif::Random;
    use super::*;

    /// CSR, SIGLBLID and GIF_STAT.
    type Seen = (u64, u64, u32);

    struct Packet {
        path: u8,
        quads: Vec<Quad>,
        /// What the manuals give for the EE to see after each quadword.
        seen: Vec<Seen>,
    }

    /// Packets of a few tags each. Many of their registers are SIGNAL, FINISH
    /// or LABEL, and other data looks like one of them. None draws.
    fn packets(random: &mut Random, count: usize) -> Vec<Packet> {
        let (mut csr, mut label) = (0x551b_4000, 0);
        let mut all = Vec::new();
        for _ in 0..count {
            let path = 1 + random.below(3) as u8;
            let mut quads = Vec::new();
            let mut seen = Vec::new();
            let tags = 1 + random.below(3);
            for tag in 1..=tags {
                let (mode, field) = (random.below(4), random.below(16));
                let registers = if field == 0 { 16 } else { field };
                let count = [0, 1, random.below(12)][random.below(3)];
                let descriptors: [usize; 16] =
                    core::array::from_fn(|_| [14, 14, 14, 15, 6, 1][random.below(6)]);
                let data = match mode {
                    0 => count * registers,
                    1 => (count * registers).div_ceil(2),
                    _ => count,
                };
                let end = tag == tags;
                let mut add = |word: u128, csr, label, done| {
                    let path = if done { 0 } else { u32::from(path) };
                    quads.push(word.to_le_bytes());
                    seen.push((csr, label, path << 10));
                };
                let names = (0..16).fold(0, |all, i| all | (descriptors[i] as u128) << (4 * i));
                let word = count as u128 | u128::from(end) << 15 | (mode as u128) << 58;
                add(
                    word | (field as u128) << 60 | names << 64,
                    csr,
                    label,
                    end && data == 0,
                );
                for i in 0..data {
                    let id = [0x60, 0x61, 0x62, 0x5f, 0x63, 0][random.below(6)];
                    let (value, mask) = (random.next(), [u32::MAX, 0xff00][random.below(2)]);
                    if mode == 0 && descriptors[i % registers] == 14 {
                        let merge = |old: u64, shift: u32| {
                            let kept = old & !(u64::from(mask) << shift);
                            kept | u64::from(value & mask) << shift
                        };
                        match id {
                            0x60 => (csr, label) = (csr | 1, merge(label, 0)),
                            0x61 => csr |= 2,
                            0x62 => label = merge(label, 32),
                            _ => (),
                        }
                    }
                    // The top bit of the address means nothing.
                    let id = id | (random.below(2) as u128) << 7;
                    let word = u128::from(value) | u128::from(mask) << 32 | id << 64;
                    add(word, csr, label, end && i + 1 == data);
                }
            }
            all.push(Packet { path, quads, seen });
        }
        all
    }

    fn seen(gif: &Gif, gs: &Reference) -> Seen {
        (gs.csr, gs.siglbl, gif.status())
    }

    fn state(gif: &mut Gif, gs: &mut Reference) -> [u8; 64] {
        let mut bytes = [0; 64];
        gif.state(gs, &mut Stream::Write(&mut bytes)).unwrap();
        bytes
    }

    #[test]
    fn packets_signal_and_end_on_their_own_quadword_wherever_they_are_cut() {
        let mut random = Random(0x3141_5926);
        for threaded in [false, true] {
            let mut gs = Reference::new().unwrap();
            assert!(!threaded || gs.enable_threaded());
            let mut gif = Gif::default();
            for (i, packet) in packets(&mut random, 3000).iter().enumerate() {
                let mut at = 0;
                while at < packet.quads.len() {
                    let left = packet.quads.len() - at;
                    let n = [1, 1 + random.below(left), left][random.below(3)];
                    let data = packet.quads[at..at + n].as_flattened();
                    at += n;
                    let ended = if random.below(2) == 0 {
                        gif.stream(&mut gs, packet.path, data)
                    } else {
                        // Every change shows at the end of a piece.
                        let before = seen(&gif, &gs);
                        let quads = data.as_chunks().0;
                        let (count, ended) = gif.stream_to_event(&mut gs, packet.path, quads);
                        let start = at - n;
                        at = start + count;
                        let labels = |seen: Seen| (seen.0, seen.1);
                        let same = |i: &usize| labels(packet.seen[*i]) == labels(before);
                        assert!((start..at - 1).all(|i| same(&i)), "packet {i} at {at}");
                        ended
                    };
                    assert_eq!(ended, at == packet.quads.len(), "packet {i}");
                    assert_eq!(seen(&gif, &gs), packet.seen[at - 1], "packet {i} at {at}");
                    for path in 1..=3 {
                        assert_eq!(gif.ready(path), ended || path == packet.path);
                    }
                    if random.below(50) == 0 {
                        let there = gs.packet_state(&mut Stream::Write(&mut [0; 64]));
                        assert_eq!(there.unwrap(), (gif.tag, gif.left));
                    }
                }
            }
        }
    }

    /// The machine keeps the packet in two places. A state holds it once.
    #[test]
    fn a_state_from_inside_a_packet_goes_on_like_the_original() {
        let mut random = Random(0x2718_2818);
        let mut gs = Reference::new().unwrap();
        let mut gif = Gif::default();
        for packet in packets(&mut random, 400) {
            let cut = random.below(packet.quads.len());
            let (before, after) = packet.quads.split_at(cut);
            gif.stream(&mut gs, packet.path, before.as_flattened());
            let saved = state(&mut gif, &mut gs);

            let mut other_gs = Reference::new().unwrap();
            let mut other = Gif::default();
            // It was inside another packet itself.
            let word = 14 << 64 | 1 << 60 | 0x8003;
            other.push(&mut other_gs, 1, word);
            other
                .state(&mut other_gs, &mut Stream::Read(&saved))
                .unwrap();
            (other_gs.csr, other_gs.siglbl) = (gs.csr, gs.siglbl);
            assert_eq!(state(&mut other, &mut other_gs), saved);

            for (gif, gs) in [(&mut gif, &mut gs), (&mut other, &mut other_gs)] {
                assert!(gif.stream(gs, packet.path, after.as_flattened()));
                assert_eq!(seen(gif, gs), *packet.seen.last().unwrap());
            }
            assert_eq!(state(&mut other, &mut other_gs), state(&mut gif, &mut gs));
        }
    }

    #[test]
    fn both_resets_make_the_next_quadword_a_tag() {
        use cpu_r5900::EeBus;
        for (register, bit) in [(0x1000_3000, 1), (0x1200_1000, 0x200)] {
            for mode in 0..3u128 {
                let mut m = super::super::Machine::new(None, 0).unwrap();
                let b = &mut m.board;
                b.gif
                    .push(&mut b.gs, 2, 14 << 64 | 1 << 60 | mode << 58 | 9);
                b.gif.enqueue(0);
                assert!(b.store(register, 4, bit));
                assert_eq!(b.gif.status(), 0);
                assert_eq!(state(&mut b.gif, &mut b.gs), [0; 64]);
                b.gif.push(&mut b.gs, 1, 14 << 64 | 1 << 60 | 0x8001);
                assert!(b.gif.push(&mut b.gs, 1, 0x61 << 64));
                assert_eq!(b.gs.csr & 2, 2, "{register:#x}, mode {mode}");
            }
        }
    }

    /// A path that may not send leaves its quadwords where they are.
    #[test]
    fn a_stopped_or_masked_path_sends_up_to_the_end_of_its_packet() {
        let empty = [0x8000u128.to_le_bytes(); 3];
        let mut gs = Reference::new().unwrap();
        let mut gif = Gif::default();
        // PATH3 may finish the packet that it is in.
        gif.push(&mut gs, 3, 2 << 58 | 0x8002);
        gif.mask = true;
        assert!(!gif.stream(&mut gs, 3, [[0; 16]; 1].as_flattened()));
        assert!(gif.stream(&mut gs, 3, [[0; 16]; 9].as_flattened()));
        assert_eq!(gif.status(), 2);
        assert!(!gif.stream(&mut gs, 3, empty.as_flattened()));
        assert!(gif.stream(&mut gs, 2, empty.as_flattened()));
        gif.stopped = true;
        assert!(!gif.stream(&mut gs, 2, empty.as_flattened()));
        let there = gs.packet_state(&mut Stream::Write(&mut [0; 64])).unwrap();
        assert_eq!(there, (Tag(0x8000), 0));
    }
}
