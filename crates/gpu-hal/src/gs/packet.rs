//! GIF packets: tags, and the register writes or image data behind them.
use super::Raster;
use emu_common::state_fields;

pub type Quad = [u8; 16];

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Tag(pub u128);
state_fields!(Tag, 0);

impl Tag {
    /// 0 for PACKED, 1 for REGLIST. The other two are image data.
    #[inline]
    pub fn mode(self) -> u32 {
        (self.0 >> 58) as u32 & 3
    }
    #[inline]
    pub fn ends_packet(self) -> bool {
        self.0 & 0x8000 != 0
    }
    /// Registers per loop.
    #[inline]
    fn registers(self) -> u32 {
        let n = (self.0 >> 60) as u32 & 15;
        if n == 0 { 16 } else { n }
    }
    /// Registers behind the tag, or quadwords of image data.
    #[inline]
    pub fn size(self) -> u32 {
        (self.0 as u32 & 32767)
            * if self.mode() >= 2 {
                1
            } else {
                self.registers()
            }
    }
    #[inline]
    fn descriptor(self, index: u32) -> usize {
        (self.0 >> (64 + index * 4)) as usize & 15
    }
    /// Whether PACKED data has quadwords that name their register themselves.
    #[inline]
    pub fn names_registers(self) -> bool {
        // A nibble of 14 becomes zero. Look only at those that count.
        let v = (self.0 >> 64) as u64 ^ 0xeeee_eeee_eeee_eeee;
        let v = !(v | v >> 1 | v >> 2 | v >> 3) & 0x1111_1111_1111_1111;
        v << (64 - 4 * self.registers()) != 0
    }
    /// The register that a PACKED quadword names itself. With it, `left`
    /// registers remain of the tag.
    #[inline]
    pub fn address(self, left: u32, quad: u128) -> Option<usize> {
        let n = self.registers();
        let index = (n - left % n) % n;
        (self.descriptor(index) == 14).then_some((quad >> 64) as usize & 127)
    }
}

/// How far a packet has been unpacked.
#[derive(Clone, Copy, Default)]
pub(super) struct Packet {
    pub tag: Tag,
    pub left: u32,
    index: u32,
    /// Q of the last ST. The next RGBAQ takes it.
    q: u32,
}
state_fields!(Packet, tag, left, index, q; |p| p.index < 16 && p.left <= 32767 * 16);

impl Packet {
    #[inline]
    fn next(&mut self) -> usize {
        let reg = self.tag.descriptor(self.index);
        self.index = (self.index + 1) % self.tag.registers();
        self.left -= 1;
        reg
    }
}

impl super::Reference {
    /// Resume an interrupted IMAGE transfer at its original pixel cursor.
    /// No new GIF tag, PRIM write or transfer setup reaches the GS.
    pub fn resume_image(&mut self, tag: Tag, left: u32) {
        debug_assert!(tag.mode() >= 2 && left > 0 && left < tag.size());
        self.restart_packet(Packet {
            tag,
            left,
            index: 0,
            q: 0x3f80_0000,
        });
    }
}

impl Raster {
    /// Carry out quadwords of GIF packets, which may start and end anywhere.
    pub(super) fn unpack(&mut self, mut quads: &[Quad]) {
        while let Some((&first, rest)) = quads.split_first() {
            let packet = &mut self.packet;
            if packet.left == 0 {
                let word = u128::from_le_bytes(first);
                let tag = Tag(word);
                *packet = Packet {
                    tag,
                    left: tag.size(),
                    index: 0,
                    q: 0x3f80_0000,
                };
                if word >> 46 & 1 != 0 && tag.mode() == 0 {
                    self.command(0, (word >> 47) as u64 & 2047);
                }
                quads = rest;
                continue;
            }
            let left = packet.left as usize;
            let mode = packet.tag.mode();
            let count = if mode == 1 { left.div_ceil(2) } else { left };
            let (part, rest) = quads.split_at(count.min(quads.len()));
            match mode {
                0 => {
                    for &quad in part {
                        self.packed(u128::from_le_bytes(quad));
                    }
                }
                1 => {
                    for &v in part.as_flattened().as_chunks().0.iter().take(left) {
                        let reg = self.packet.next();
                        if reg < 14 {
                            self.command(reg, u64::from_le_bytes(v));
                        }
                    }
                }
                _ => {
                    self.packet.left -= part.len() as u32;
                    self.image(part.as_flattened().as_chunks().0);
                }
            }
            quads = rest;
        }
    }

    fn packed(&mut self, quad: u128) {
        let reg = self.packet.next();
        let [a, b, c, d] = core::array::from_fn(|n| u64::from((quad >> (32 * n)) as u32));
        match reg {
            0 => self.command(0, a & 2047),
            1 => {
                let color = a & 255 | (b & 255) << 8 | (c & 255) << 16 | (d & 255) << 24;
                self.command(1, color | u64::from(self.packet.q) << 32);
            }
            2 => {
                self.packet.q = c as u32;
                self.command(2, quad as u64);
            }
            3 => self.command(3, a & 16383 | (b & 16383) << 16),
            4 | 5 | 12 | 13 => {
                let z = if reg & 1 != 0 {
                    c
                } else {
                    (c >> 4) & 0xffffff | ((d >> 4) & 255) << 24
                };
                // ADC keeps the vertex from drawing.
                let reg = reg | if d & 0x8000 != 0 { 8 } else { 0 };
                self.command(reg, a & 65535 | (b & 65535) << 16 | z << 32);
            }
            10 => self.command(10, (d >> 4) << 56),
            14 => self.command(c as usize & 127, quad as u64),
            15 => (),
            _ => self.command(reg, quad as u64),
        }
    }

    #[inline]
    pub(super) fn command(&mut self, id: usize, v: u64) {
        #[cfg(any(feature = "ps2-debug", test))]
        self.record(id as u16, v);
        self.reg(id, v);
    }

    pub(super) fn image(&mut self, words: &[[u8; 8]]) {
        #[cfg(any(feature = "ps2-debug", test))]
        for &v in words {
            self.record(super::op::IMAGE, u64::from_le_bytes(v));
        }
        self.upload_words(words);
    }
}
