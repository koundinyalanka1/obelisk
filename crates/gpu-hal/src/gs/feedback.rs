//! GS User's Manual §§5.2–5.3. Sample the PCRTC at the end of each
//! selected raster, independently of the host's presentation cadence.
#[cfg(any(feature = "ps2-debug", test))]
use super::op;
use super::{Raster, Reference, Surface, channel, channels, expand, footprint::Pages};

#[derive(Clone, Copy)]
struct Source {
    surface: Surface,
    origin: usize,
    last: usize,
    mag: usize,
    x: usize,
    y: usize,
}

impl Source {
    fn circuit(
        d: &[u64; 16],
        n: usize,
        beam: usize,
        interlace: bool,
        field: usize,
    ) -> Option<Self> {
        if d[0] & (1 << n) == 0 {
            return None;
        }
        let fb = d[7 + n * 2];
        let window = d[8 + n * 2];
        let dy = (window >> 12) as usize & 2047;
        let line = beam.checked_sub(dy)?;
        if line > (window >> 44) as usize & 2047 {
            return None;
        }
        let mut y = (line >> usize::from(interlace)) / (1 + ((window >> 27) as usize & 3));
        if interlace && d[2] & 2 == 0 {
            y = y * 2 + field;
        }
        let surface = Surface::display(fb);
        if !matches!(surface.format, 0 | 1 | 2 | 10) {
            emu_common::probe::gap("GS-EXTWRITE-source", u32::from(surface.format));
            return None;
        }
        let origin = window as usize & 4095;
        Some(Self {
            surface,
            origin,
            last: origin + ((window >> 32) as usize & 4095),
            mag: 1 + ((window >> 23) as usize & 15),
            x: (fb >> 32) as usize & 2047,
            y: y + ((fb >> 43) as usize & 2047),
        })
    }

    fn pages(self, start: usize, end: usize) -> Pages {
        let left = start.max(self.origin);
        let right = end.min(self.last);
        if left > right {
            return Pages::EMPTY;
        }
        let x = |i| self.x + (i - self.origin) / self.mag;
        Pages::rect(self.surface, [(x(left), x(right)), (self.y, self.y)])
    }

    fn pixel(self, r: &Raster, at: usize) -> Option<u32> {
        if !(self.origin..=self.last).contains(&at) {
            return None;
        }
        let word = r.raw_read(self.surface, self.x + (at - self.origin) / self.mag, self.y);
        Some(if self.surface.format == 1 {
            word | 0x80000000
        } else {
            expand(word, self.surface)
        })
    }
}

fn merge(pm: u64, first: Option<u32>, second: u32, bg: u32) -> u32 {
    let Some(top) = first else {
        return second;
    };
    let alpha = if pm & 32 != 0 {
        (pm >> 8) as u32 & 255
    } else {
        ((top >> 24) * 2).min(255)
    };
    let under = if pm & 128 == 0 { second } else { bg };
    let rgb = channels(|i| (channel(top, i) * alpha + channel(under, i) * (255 - alpha)) / 255);
    let a = if pm & 64 == 0 { top } else { second };
    rgb & 0xffffff | a & 0xff000000
}

fn convert(c: u32, am: u32, cm: u32) -> u32 {
    if am | cm == 0 {
        return c;
    }
    // Studio-range YCbCr. Round once, keeping negative chroma in
    // signed arithmetic until after the offset has been added.
    let [r, g, b, a] = c.to_le_bytes().map(i32::from);
    let scale =
        |v: i32, span: i32, offset: i32| ((span * v + offset * 255000 + 127500) / 255000) as u32;
    let y = scale(299 * r + 587 * g + 114 * b, 219, 16);
    let alpha = match am {
        0 => a as u32,
        1 => y,
        2 => y >> 1,
        _ => 0,
    };
    let rgb = match cm {
        0 => c & 0xffffff,
        1 => y * 0x010101,
        2 => {
            let cb = scale(500 * b - 169 * r - 331 * g, 224, 128);
            let cr = scale(500 * r - 419 * g - 81 * b, 224, 128);
            y | cb << 8 | cr << 16
        }
        _ => a as u32 * 0x010101,
    };
    rgb | alpha << 24
}

impl Reference {
    /// True on the last sampled line. The board handles EDWINT on that
    /// HBLANK, even with host scanout disabled.
    pub fn feedback_line(&mut self, line: u16) -> bool {
        let d = self.display;
        let buf = d[11];
        let ext = d[12];
        let interlace = d[2] & 1 != 0;
        let field = if interlace {
            (self.csr >> 13) as usize & 1
        } else {
            0
        };
        let beam = (usize::from(line) << usize::from(interlace)) + field;
        let Some(dy) = beam.checked_sub((ext >> 12) as usize & 2047) else {
            return false;
        };
        let dy = dy >> usize::from(interlace);
        let step = 1 + ((ext >> 27) as usize & 3);
        let row = dy / step;
        let last = (ext >> 44) as usize & 2047;
        if !dy.is_multiple_of(step) || row > last {
            return false;
        }
        let fbin = (buf >> 20) as u32 & 3;
        if fbin > 1 {
            emu_common::probe::gap("GS-EXTWRITE-input", fbin);
            return false;
        }
        let dst = Surface {
            base: buf as usize & 16383,
            width: (buf >> 14) as usize & 63,
            format: 0,
        };
        let x = (buf >> 32) as usize & 2047;
        let y = ((buf >> 43) as usize & 2047)
            + if interlace && buf & (1 << 22) == 0 {
                row * 2 + field
            } else {
                row
            };
        let start = ext as usize & 4095;
        let stride = 1 + ((ext >> 23) as usize & 15);
        let len = 1 + ((ext >> 32) as usize & 4095);
        let am = (buf >> 23) as u32 & 3;
        let cm = (buf >> 25) as u32 & 3;
        let bg = d[14] as u32 & 0xffffff;
        let first = if fbin == 0 {
            Source::circuit(&d, 0, beam, interlace, field)
        } else {
            None
        };
        let second = Source::circuit(&d, 1, beam, interlace, field);
        let mut reads = Pages::EMPTY;
        for source in [first, second].into_iter().flatten() {
            reads.insert(source.pages(start, start + stride * (len - 1)));
        }
        let writes = Pages::rect(dst, [(x, x + len - 1), (y, y)]);
        #[cfg(any(feature = "ps2-debug", test))]
        let csr = self.csr;
        let r = self.settled();
        #[cfg(any(feature = "ps2-debug", test))]
        if r.recording.is_some() {
            for (i, v) in (0..).zip(d) {
                r.record(op::DISPLAY + i, v);
            }
            r.record(op::CSR, csr);
            r.record(op::FEEDBACK, u64::from(line));
        }
        r.sync_for_cpu(reads, writes);
        // A destination may alias a source. Stage just this row. The next
        // HBLANK must see the write and any intervening GIF commands.
        let mut pixels = [0u32; 4096];
        for (i, v) in pixels[..len].iter_mut().enumerate() {
            let at = start + i * stride;
            let c2 = second.and_then(|s| s.pixel(r, at)).unwrap_or(bg);
            let c1 = first.and_then(|s| s.pixel(r, at));
            *v = convert(merge(d[0], c1, c2, bg), am, cm);
        }
        for (i, &v) in pixels[..len].iter().enumerate() {
            r.raw_write(dst, x + i, y, v);
        }
        row == last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DEST: Surface = Surface {
        base: 65,
        width: 1,
        format: 0,
    };

    fn display() -> Reference {
        let mut gs = Reference::new().unwrap();
        gs.display[0] = 2;
        gs.display[9] = (1 << 9) | (3 << 32) | (6 << 43);
        // Four source pixels, horizontally magnified by two, at (20,4).
        gs.display[10] = 20 | 4 << 12 | 1 << 23 | 7 << 32 | 3 << 44;
        gs.display[11] = 65 | 1 << 14 | 1 << 20 | 1 << 22 | 9 << 32 | 5 << 43;
        gs.display[12] = 20 | 4 << 12 | 3 << 23 | 1 << 27 | 1 << 32 | 1 << 44;
        gs
    }

    #[test]
    fn feedback_samples_display_coordinates_and_marks_the_last_row() {
        let mut gs = display();
        let src = Surface::display(gs.display[9]);
        gs.write(src, 3, 6, 0x11112222);
        gs.write(src, 5, 8, 0xaaaabbbb);
        assert!(!gs.feedback_line(3));
        assert!(!gs.feedback_line(4));
        assert_eq!(gs.read(DEST, 9, 5), 0x11112222);
        assert!(!gs.feedback_line(5));
        assert_eq!(gs.read(DEST, 10, 6), 0);
        assert!(gs.feedback_line(6));
        assert_eq!(gs.read(DEST, 10, 6), 0xaaaabbbb);
        assert_eq!(gs.read(DEST, 11, 6), 0);
    }

    #[test]
    fn feedback_reads_each_line_before_overwriting_an_alias() {
        let mut gs = display();
        gs.display[11] = 1 << 14 | 1 << 20 | 4 << 32 | 6 << 43;
        gs.display[12] = 20 | 4 << 12 | 1 << 23 | 3 << 32;
        let src = Surface::display(gs.display[9]);
        for x in 3..=6 {
            gs.write(src, x, 6, x as u32);
        }
        assert!(gs.feedback_line(4));
        for x in 4..=7 {
            assert_eq!(gs.read(src, x, 6), x as u32 - 1);
        }
    }

    #[test]
    fn feedback_interleaves_destination_fields_and_respects_read_mode() {
        let mut gs = display();
        gs.display[2] = 1;
        gs.display[11] &= !(1 << 22);
        gs.display[12] = 20 | 4 << 12;
        let src = Surface::display(gs.display[9]);
        gs.write(src, 3, 6, 0x10203040);
        gs.write(src, 3, 7, 0x55667788);
        assert!(gs.feedback_line(2));
        gs.csr |= 1 << 13;
        assert!(gs.feedback_line(2));
        assert_eq!(gs.read(DEST, 9, 5), 0x10203040);
        assert_eq!(gs.read(DEST, 9, 6), 0x55667788);
        gs.display[2] = 3;
        assert!(gs.feedback_line(2));
        assert_eq!(gs.read(DEST, 9, 6), 0x10203040);
    }

    #[test]
    fn feedback_merges_alpha_independently_and_samples_background() {
        let mut gs = display();
        gs.display[0] = 3 | 1 << 6;
        gs.display[7] = 1 | 1 << 9;
        gs.display[8] = gs.display[10];
        gs.display[9] |= 1 << 15; // 24-bit circuit two has implicit alpha 0x80.
        gs.display[11] &= !(1 << 20);
        gs.display[12] = 18 | 4 << 12 | 1 << 23 | 1 << 32;
        gs.display[14] = 0x234567;
        gs.write(Surface::display(gs.display[7]), 0, 0, 0x400000ff);
        gs.write(Surface::display(gs.display[9]), 3, 6, 0xff0000);
        assert!(gs.feedback_line(4));
        assert_eq!(gs.read(DEST, 9, 5), 0x00234567);
        assert_eq!(gs.read(DEST, 10, 5), 0x807f0080);
    }

    #[test]
    fn feedback_color_and_alpha_modes_use_studio_range() {
        assert_eq!(convert(0x30123456, 0, 0), 0x30123456);
        assert_eq!(convert(0x30000000, 1, 1), 0x10101010);
        assert_eq!(convert(0x30ffffff, 2, 2), 0x758080eb);
        assert_eq!(convert(0x300000ff, 3, 2), 0x00f05a51);
        assert_eq!(convert(0x30123456, 3, 3), 0x00303030);
    }
}
