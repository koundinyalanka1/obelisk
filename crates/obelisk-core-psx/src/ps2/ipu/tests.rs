use super::vlc::*;
use super::*;

/// Builds a bitstream MSB first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    len: usize,
}
impl Bits {
    fn put(&mut self, value: u32, n: u32) -> &mut Self {
        for i in (0..n).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value >> i & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.len % 8);
            }
            self.len += 1;
        }
        self
    }
    fn code(&mut self, (code, len, ..): Vlc) -> &mut Self {
        self.put(code, len.into())
    }
    fn bits(&mut self, s: &str) -> &mut Self {
        self.code(vlc(s, 0, 0))
    }
    fn align(&mut self) -> &mut Self {
        while !self.len.is_multiple_of(8) {
            self.put(0, 1);
        }
        self
    }
    fn dc(&mut self, chroma: bool, diff: i32) -> &mut Self {
        let size = 32 - diff.unsigned_abs().leading_zeros();
        self.code(find(
            if chroma { &CHROMA_CODES } else { &LUMA_CODES },
            size as u8,
            0,
        ));
        let v = if diff > 0 {
            diff
        } else {
            diff + (1 << size) - 1
        };
        self.put(v as u32, size)
    }
    /// One coefficient from a table, or as an MPEG-2 escape.
    fn ac(&mut self, table: &[Vlc], run: u8, level: i32) -> &mut Self {
        let magnitude = level.unsigned_abs();
        match table
            .iter()
            .chain(&SHARED_CODES)
            .find(|c| (c.2, u32::from(c.3)) == (run, magnitude))
        {
            Some(&c) => self.code(c).put(u32::from(level < 0), 1),
            None => self
                .bits("0000 01")
                .put(run.into(), 6)
                .put(level as u32 & 0xfff, 12),
        }
    }
    fn quadwords(&self) -> Vec<u128> {
        self.bytes
            .chunks(16)
            .map(|c| {
                let mut q = [0; 16];
                q[..c.len()].copy_from_slice(c);
                u128::from_le_bytes(q)
            })
            .collect()
    }
}
fn find(list: &[Vlc], a: u8, b: u8) -> Vlc {
    *list.iter().find(|c| (c.2, c.3) == (a, b)).unwrap()
}
fn bytes_to_quadwords(bytes: &[u8]) -> Vec<u128> {
    let mut b = Bits::default();
    for &v in bytes {
        b.put(v.into(), 8);
    }
    b.quadwords()
}

/// Pushes one quadword at a time and drains all output after each.
fn trickle(ipu: &mut Ipu, words: &[u128]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut words = words.iter().copied().peekable();
    loop {
        let mut progress = false;
        while let Some(q) = ipu.pop() {
            out.extend_from_slice(&q.to_le_bytes());
            progress = true;
        }
        if let Some(&w) = words.peek()
            && ipu.push(w)
        {
            words.next();
            progress = true;
        }
        if !progress {
            return out;
        }
    }
}
/// Keeps the input FIFO full and drains output only when input stalls.
fn flood(ipu: &mut Ipu, words: &[u128]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut words = words.iter().copied().peekable();
    loop {
        let mut progress = false;
        while let Some(&w) = words.peek()
            && ipu.push(w)
        {
            words.next();
            progress = true;
        }
        if let Some(q) = ipu.pop() {
            out.extend_from_slice(&q.to_le_bytes());
            progress = true;
        }
        if !progress {
            return out;
        }
    }
}
fn kraft(lists: &[&[Vlc]], bits: u8) -> u32 {
    lists
        .iter()
        .flat_map(|l| l.iter())
        .map(|c| 1 << (bits - c.1))
        .sum()
}
const BUSY: u64 = 1 << 31;

#[test]
fn code_tables_fill_the_space_the_standard_assigns() {
    assert_eq!(kraft(&[&ADDRESS_CODES], 11), 2026);
    assert_eq!(kraft(&[&I_CODES], 6), 48);
    assert_eq!(kraft(&[&P_CODES], 6), 63);
    assert_eq!(kraft(&[&B_CODES], 6), 63);
    assert_eq!(kraft(&[&PATTERN_CODES], 9), 511);
    assert_eq!(kraft(&[&MOTION_CODES], 10), 1012);
    assert_eq!(kraft(&[&LUMA_CODES], 9), 512);
    assert_eq!(kraft(&[&CHROMA_CODES], 10), 1024);
    // Table zero leaves only the twelve-zero prefix unused; table one
    // leaves nine more 1/4096 parts.
    assert_eq!(kraft(&[&ZERO_CODES, &SHARED_CODES], 16), 65536 - 16);
    assert_eq!(kraft(&[&ONE_CODES, &SHARED_CODES], 16), 65536 - 144);

    // The expanded lookups hold exactly those codes.
    let filled = |t: &[Entry]| t.iter().filter(|e| e.len != 0).count();
    assert_eq!(filled(&vlc::ADDRESS), 2026);
    assert_eq!(filled(&BLOCK_PATTERN), 511);
    assert_eq!(filled(&MOTION), 1012);
    assert_eq!(filled(&LUMA_DC), 512);
    assert_eq!(filled(&CHROMA_DC), 1024);
    for (table, expect) in [(&TABLE_ZERO, 65536 - 16), (&TABLE_ONE, 65536 - 144)] {
        let decoded = (0..=u16::MAX)
            .filter(|&p| {
                Cursor::new(u32::from(p) << 16)
                    .coefficient(table, false, false)
                    .is_some()
            })
            .count();
        assert_eq!(decoded, expect);
    }
}

#[test]
fn scans_are_permutations_and_tables_hold_each_value_once() {
    for scan in [ZIGZAG, ALTERNATE] {
        let mut seen = [false; 64];
        for i in scan {
            assert!(!std::mem::replace(&mut seen[i], true));
        }
    }
    let mut cbp: Vec<u8> = PATTERN_CODES.iter().map(|c| c.2).collect();
    cbp.sort_unstable();
    assert_eq!(cbp, (0..64).collect::<Vec<u8>>());
    // Both coefficient tables code the same 111 pairs, EOB and the escape.
    let pairs = |l: &[Vlc]| {
        let mut v: Vec<_> = l.iter().chain(&SHARED_CODES).map(|c| (c.2, c.3)).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    assert_eq!(pairs(&ZERO_CODES).len(), 113);
    assert_eq!(pairs(&ZERO_CODES), pairs(&ONE_CODES));
}

#[test]
fn vdec_reports_each_code_with_its_length() {
    let mut s = Bits::default();
    s.bits("1")
        .bits("0000 0001 000")
        .bits("0000 0001 111")
        .bits("0001 0")
        .bits("0000 101")
        .bits("1")
        .bits("1")
        .bits("11");
    s.put(u32::MAX, 32).put(u32::MAX, 32);
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    for q in s.quadwords() {
        assert!(ipu.push(q));
    }
    let vdec = |ipu: &mut Ipu, table: u32| {
        ipu.irq = false;
        ipu.reg(0, Some(0x3000_0000 | table << 26));
        assert_eq!(ipu.reg(1, None) & BUSY, 0);
        assert!(ipu.irq);
        ipu.reg(0, None)
    };
    // Increment 1, then the escape.
    assert_eq!(vdec(&mut ipu, 0), 0x0001_0001);
    assert_eq!(vdec(&mut ipu, 0), 0x000b_0023);
    // Stuffing is an MPEG-1 code: invalid otherwise, and left unread.
    assert_eq!(vdec(&mut ipu, 0), 0);
    assert_ne!(ipu.reg(1, None) & ECD as u64, 0);
    ipu.reg(1, Some(MP1));
    assert_eq!(vdec(&mut ipu, 0), 0x000b_0022);
    assert_eq!(ipu.reg(1, None) & ECD as u64, 0);
    // A P-picture type with motion, pattern and quantiser flags.
    ipu.reg(1, Some(2 << 24));
    assert_eq!(vdec(&mut ipu, 1), 0x0005_001a);
    // Motion code -5 with its sign bit, then 0, then dmvector -1.
    assert_eq!(vdec(&mut ipu, 2), 0x0008_fffb);
    assert_eq!(vdec(&mut ipu, 2), 0x0001_0000);
    assert_eq!(vdec(&mut ipu, 3), 0x0002_ffff);
    assert_eq!(ipu.reg(3, None), 0xffff_ffff);
    assert_eq!(ipu.reg(2, None) & 127, 39);
}

#[test]
fn window_and_fifo_split_account_for_every_quadword() {
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(8));
    let words: Vec<u128> = (1..=8u128)
        .map(|i| i * 0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100)
        .collect();
    for &w in &words {
        assert!(ipu.push(w));
    }
    assert!(!ipu.push(0));
    assert_eq!(ipu.reg(2, None), 8 | 8 << 8);
    assert_eq!(ipu.reg(1, None) & 15, 8);
    // FDEC peeks 32 bits at BP without consuming them.
    ipu.reg(0, Some(0x4000_0000));
    let expect = u64::from((words[0].swap_bytes() << 8 >> 96) as u32);
    assert_eq!(ipu.reg(0, None), expect);
    assert_eq!(ipu.reg(3, None), expect);
    assert_eq!(ipu.reg(2, None), 8 | 7 << 8 | 1 << 16);
    // Skipping past the first quadword retires it.
    ipu.reg(0, Some(0x4000_003f));
    ipu.reg(0, Some(0x4000_003f));
    assert_eq!(ipu.reg(2, None), 6 | 6 << 8 | 1 << 16);
    let expect = (words[1].swap_bytes() << 6 >> 96) as u32;
    assert_eq!(ipu.reg(3, None), u64::from(expect));
    // BCLR empties both, and TOP has nothing to show.
    ipu.reg(0, Some(0));
    assert_eq!(ipu.reg(2, None), 0);
    assert_ne!(ipu.reg(3, None) >> 63, 0);
}

#[test]
fn idec_converts_a_slice_and_stops_at_the_next_start_code() {
    let mut s = Bits::default();
    let macroblock = |s: &mut Bits, first: i32| {
        s.bits("1");
        for d in [first, 0, 0, 0] {
            s.dc(false, d).bits("10");
        }
        for _ in 0..2 {
            s.dc(true, 0).bits("10");
        }
    };
    macroblock(&mut s, 0);
    s.bits("1");
    macroblock(&mut s, 1);
    s.align().put(0x0000_01b3, 32).put(u32::MAX, 32);
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    ipu.reg(0, Some(0x1000_0000 | 8 << 16));
    assert_ne!(ipu.reg(3, None) >> 63, 0);
    let out = trickle(&mut ipu, &s.quadwords());
    // DC 128 is Y 128, and prediction carries the +1 into every later block.
    assert_eq!(out.len(), 2048);
    assert!(out[..1024].chunks(4).all(|p| p == [130, 130, 130, 0x80]));
    assert!(out[1024..].chunks(4).all(|p| p == [132, 132, 132, 0x80]));
    let ctrl = ipu.reg(1, None);
    assert_eq!(ctrl & BUSY, 0);
    assert_eq!(ctrl & u64::from(ECD | SCD), u64::from(SCD));
    assert_eq!(ipu.reg(3, None), 0x0000_01b3);
}

#[test]
fn bdec_dequantises_coded_blocks_into_halfwords() {
    // A non-intra macroblock with only Y3 coded: (0, +1) through the
    // first-coefficient code, then the end of the block.
    let mut s = Bits::default();
    s.code(find(&PATTERN_CODES, 4, 0)).bits("10").bits("10");
    s.put(0xff, 8).put(u32::MAX, 32).put(u32::MAX, 32);
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    ipu.reg(0, Some(0x2000_0000 | 8 << 16));
    let out = trickle(&mut ipu, &s.quadwords());
    let halves: Vec<i16> = out
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    assert_eq!(halves.len(), 384);
    // (2 + 1) * 16 * 16 / 32 = 24, which is 3 after the transform.
    for (i, &v) in halves[..256].iter().enumerate() {
        assert_eq!(v, if i / 16 >= 8 && i % 16 >= 8 { 3 } else { 0 }, "{i}");
    }
    assert!(halves[256..].iter().all(|&v| v == 0));
    let ctrl = ipu.reg(1, None);
    assert_eq!(ctrl >> 8 & 63, 4);
    assert_eq!(ctrl & u64::from(ECD | SCD), 0);

    // An intra macroblock in field DCT with an escaped AC term in Y0, a
    // reset DC predictor and the alternate scan.
    let mut s = Bits::default();
    s.dc(false, -3).ac(&ZERO_CODES, 2, -60).bits("10");
    for _ in 0..3 {
        s.dc(false, 0).bits("10");
    }
    for _ in 0..2 {
        s.dc(true, 0).bits("10");
    }
    s.align().put(0x0000_0101, 32).put(u32::MAX, 32);
    ipu.reg(1, Some(ALTERNATE_SCAN));
    ipu.reg(0, Some(0));
    ipu.reg(0, Some(0x2e00_0000 | 4 << 16));
    let out = trickle(&mut ipu, &s.quadwords());
    let halves: Vec<i16> = out
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let mut coef = [0i16; 64];
    coef[0] = 125 * 8;
    // |-60| * weight * 8 / 16, then the mismatch toggle of an even sum.
    let at = ALTERNATE[3];
    coef[at] = -(60 * i32::from(DEFAULT_INTRA[at]) * 8 / 16) as i16;
    if coef.iter().map(|&c| i32::from(c)).sum::<i32>() % 2 == 0 {
        coef[63] ^= 1;
    }
    let y0 = idct(&coef).map(|p| p.clamp(0, 255) as i16);
    for (i, &v) in y0.iter().enumerate() {
        assert_eq!(halves[2 * (i / 8) * 16 + i % 8], v, "{i}");
    }
    // Field rows interleave Y0 with Y2, which predicts from Y0's DC.
    assert_eq!(halves[16], 125);
    let ctrl = ipu.reg(1, None);
    assert_eq!(ctrl >> 8 & 63, 63);
    assert_eq!(ctrl & u64::from(ECD | SCD), u64::from(SCD));
    assert_eq!(ipu.reg(3, None), 0x0000_0101);
}

#[test]
fn any_input_split_decodes_the_same_slice() {
    // Several intra macroblocks with pseudo-random coefficients, quantiser
    // changes and escapes, decoded with table one.
    let mut seed = 0x1234_5678u32;
    let mut next = |n: u32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 8) % n
    };
    let mut s = Bits::default();
    for mb in 0..6 {
        if mb > 0 {
            s.bits("1");
        }
        if mb % 2 == 1 {
            s.bits("01").put(next(31) + 1, 5);
        } else {
            s.bits("1");
        }
        for block in 0..6 {
            s.dc(block >= 4, next(41) as i32 - 20);
            let mut pos = 1;
            loop {
                let run = next(6) as u8;
                if pos + u32::from(run) > 63 || next(5) == 0 {
                    break;
                }
                pos += u32::from(run) + 1;
                let level = next(80) as i32 - 40;
                s.ac(&ONE_CODES, run, if level == 0 { 1 } else { level });
            }
            s.bits("0110");
        }
    }
    s.align().put(0x0000_01af, 32).put(u32::MAX, 32);
    let words = s.quadwords();
    let decode = |feed: fn(&mut Ipu, &[u128]) -> Vec<u8>, bp: u32| {
        let mut ipu = Ipu::default();
        ipu.reg(1, Some(IVF | QST));
        ipu.reg(0, Some(bp));
        ipu.reg(0, Some(0x1800_0000 | 12 << 16));
        let out = feed(&mut ipu, &words);
        assert_eq!(
            ipu.reg(1, None) & u64::from(BUSY as u32 | ECD | SCD),
            u64::from(SCD)
        );
        out
    };
    let saturated = decode(flood, 0);
    assert_eq!(saturated.len(), 6 * 512);
    assert_eq!(decode(trickle, 0), saturated);
}

#[test]
fn csc_thresholds_and_rgb16_output() {
    // White, mid grey and black rows of luminance with neutral chroma.
    let mut ycc = [128u8; 384];
    ycc[..96].fill(235);
    ycc[96..192].fill(100);
    ycc[192..256].fill(16);
    let words = bytes_to_quadwords(&ycc);
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0x9000_0000 | 0x90 << 16 | 0x10));
    ipu.reg(0, Some(0x7000_0001));
    let out = trickle(&mut ipu, &words);
    assert_eq!(out.len(), 1024);
    assert_eq!(out[..4], [255, 255, 255, 0x80]);
    // Grey falls under TH1, and black under TH0 clears to zero.
    assert_eq!(out[96 * 4..96 * 4 + 4], [98, 98, 98, 0x40]);
    assert_eq!(out[1020..], [0, 0, 0, 0]);
    assert_eq!(ipu.reg(1, None) & BUSY, 0);

    ipu.reg(0, Some(0x7800_0001));
    let out = trickle(&mut ipu, &words);
    let pixel = |i: usize| u16::from_le_bytes([out[2 * i], out[2 * i + 1]]);
    assert_eq!(out.len(), 512);
    assert_eq!(pixel(0), 0x7fff);
    assert_eq!(pixel(96), 0x8000 | (12 * 0x421));
    assert_eq!(pixel(255), 0);
    // Row 6 starts with a dither offset of -3, which drops grey to 11.
    ipu.reg(0, Some(0x7c00_0001));
    let out = trickle(&mut ipu, &words);
    assert_eq!(
        u16::from_le_bytes([out[192], out[193]]),
        0x8000 | (11 * 0x421)
    );
}

#[test]
fn pack_picks_the_nearest_clut_entry() {
    // Black, white twice (ties keep the lower index), red, then blues.
    let clut = [0u16, 0x7fff, 0x7fff, 0x001f]
        .into_iter()
        .chain([0x7c00; 12]);
    let mut s = Bits::default();
    for c in clut {
        s.put(u32::from(c.swap_bytes()), 16);
    }
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    for q in s.quadwords() {
        assert!(ipu.push(q));
    }
    ipu.reg(0, Some(0x6000_0000));
    assert_eq!(ipu.reg(1, None) & BUSY, 0);
    assert_eq!(ipu.clut[3], 0x001f);
    // Even pixels white, odd pixels near red.
    let rgba: Vec<u8> = (0..256)
        .flat_map(|i| {
            if i % 2 == 0 {
                [255, 255, 255, 0x80]
            } else {
                [250, 10, 10, 0x80]
            }
        })
        .collect();
    ipu.reg(0, Some(0x8000_0001));
    let out = trickle(&mut ipu, &bytes_to_quadwords(&rgba));
    assert_eq!(out.len(), 128);
    assert!(out.iter().all(|&b| b == 0x31));
}

#[test]
fn setiq_loads_zigzag_order_and_reset_keeps_matrices() {
    let mut s = Bits::default();
    for i in 1..=64 {
        s.put(i, 8);
    }
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    for q in s.quadwords() {
        assert!(ipu.push(q));
    }
    ipu.reg(0, Some(0x5800_0000));
    assert_eq!(ipu.reg(1, None) & BUSY, 0);
    for (scan, &raster) in ZIGZAG.iter().enumerate() {
        assert_eq!(ipu.inter_matrix[raster], scan as u8 + 1);
    }
    assert_eq!(ipu.intra_matrix, DEFAULT_INTRA);
    // Reset with the reserved DC precision.
    ipu.irq = false;
    ipu.reg(1, Some(1 << 30 | 3 << 16));
    assert_eq!(ipu.inter_matrix[ZIGZAG[5]], 6);
    assert_eq!(ipu.reg(1, None), 1 << 16);
    assert_eq!(ipu.reg(2, None), 0);
    assert!(ipu.irq);
}

#[test]
fn start_code_search_flags_garbage_after_zero_bytes() {
    // BDEC of an uncoded-pattern macroblock followed by a zero byte and
    // then bytes that are not a start code.
    let mut s = Bits::default();
    s.code(find(&PATTERN_CODES, 0, 0));
    s.align().put(0, 8).put(0x0000_0500, 32).put(u32::MAX, 32);
    let mut ipu = Ipu::default();
    ipu.reg(0, Some(0));
    ipu.reg(0, Some(0x2000_0000));
    let out = trickle(&mut ipu, &s.quadwords());
    assert!(out.iter().all(|&b| b == 0));
    assert_eq!(ipu.reg(1, None) & u64::from(ECD | SCD), u64::from(ECD));
    assert_eq!(ipu.reg(3, None), 0x0000_0500);
}

#[test]
fn idct_tracks_the_exact_transform() {
    let mut seed = 7u32;
    for _ in 0..300 {
        let mut coef = [0i16; 64];
        for c in &mut coef {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            if seed >> 30 == 0 {
                *c = ((seed >> 8) % 1024) as i16 - 512;
            }
        }
        let fast = idct(&coef);
        for (i, &p) in fast.iter().enumerate() {
            let (y, x) = (i / 8, i % 8);
            let mut s = 0.0;
            for (j, &f) in coef.iter().enumerate() {
                let (v, u) = (j / 8, j % 8);
                let c = |k: usize| if k == 0 { 0.5f64.sqrt() } else { 1.0 };
                let w = |n: usize, k: usize| {
                    ((2 * n + 1) as f64 * k as f64 * std::f64::consts::PI / 16.0).cos()
                };
                s += c(u) * c(v) * f64::from(f) * w(x, u) * w(y, v);
            }
            assert!((f64::from(p) - s / 4.0).abs() <= 1.0, "{p} vs {}", s / 4.0);
        }
    }
}
