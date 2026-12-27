//! Word-stream VIF decoder. Bit and component state survive DMA tags and
//! field boundaries, including V3 packets that straddle quadwords.
use super::gif::Gif;
use cpu_r5900::vu::VuCore;
use gpu_hal::gs::Reference;

#[derive(Clone, Default)]
pub(super) struct Vif {
    // Only for ordering worker predictions. Never used for guest timing.
    pub launches: u64,
    pub kicks: u32,
    #[cfg(feature = "ps2-metrics")]
    pub unpack_counts: [u64; 2],
    pub regs: [u32; 24],
    code: u32,
    left: u32,
    addr: usize,
    cycle: usize,
    packed: u128,
    bits: usize,
    pub irq: bool,
    // DMAC can fill the input FIFO even when VIS holds the decoder.
    // VIF0 holds eight quadwords, VIF1 sixteen. Retain only unread words.
    queued: u8,
    fifo: [[u32; 32]; 2],
}

impl emu_common::state::State for Vif {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        use emu_common::state::InvalidState;
        self.regs.state(s)?;
        self.code.state(s)?;
        self.left.state(s)?;
        self.addr.state(s)?;
        self.cycle.state(s)?;
        self.packed.state(s)?;
        self.bits.state(s)?;
        // A zero count preserves the original IRQ byte and record length.
        let mut header = u8::from(self.irq) | self.queued << 1;
        header.state(s)?;
        if self.bits > 96
            || self.left > 262144
            || self.addr > 1 << 22
            || self.cycle > 256
            || header >> 1 > 64
        {
            return Err(InvalidState);
        }
        self.irq = header & 1 != 0;
        self.queued = header >> 1;
        self.fifo.as_flattened_mut()[..self.queued as usize].state(s)
    }
}

/// The lengths of a write cycle, CL and WL.
fn cycle_lengths(cycle: u32) -> (usize, usize) {
    let length = |v: usize| (v.wrapping_sub(1) & 255) + 1;
    let wl = length(cycle as usize >> 8);
    // CL zero writes successive rows without gaps. WL still determines
    // when the mask and column indices start over.
    let cl = (cycle & 255) as usize;
    (if cl == 0 { wl } else { cl }, wl)
}
/// The elements of an UNPACK, their size, and the bits for a row.
fn unpack_shape(code: u32) -> (usize, usize, usize) {
    let op = code >> 24;
    let n = ((op >> 2 & 3) + 1) as usize;
    let size = 32 >> (op & 3);
    let bits = if size == 4 { 16 } else { n * size };
    (n, size, bits)
}
fn half_words(word: u64, unsigned: bool) -> [u32; 4] {
    let half = [
        word as u16,
        (word >> 16) as u16,
        (word >> 32) as u16,
        (word >> 48) as u16,
    ];
    if unsigned {
        half.map(u32::from)
    } else {
        half.map(|x| x as i16 as u32)
    }
}

fn vector_bytes(lanes: [u32; 4]) -> [u8; 16] {
    let mut bytes = [0; 16];
    for (dst, lane) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(lanes) {
        *dst = lane.to_le_bytes();
    }
    bytes
}

/// The rows of an UNPACK, or the instructions of an MPG.
fn number(code: u32) -> u32 {
    ((code >> 16 & 255).wrapping_sub(1) & 255) + 1
}
/// The words behind any other command.
fn words(code: u32) -> u32 {
    match code >> 24 & 127 {
        0x20 => 1,
        0x30 | 0x31 => 4,
        0x4a => 2 * number(code),
        0x50 | 0x51 if code & 65535 == 0 => 262144,
        0x50 | 0x51 => (code & 65535) * 4,
        _ => 0,
    }
}

/// Follows the packets in a stream ahead of the VIF, to the next word that
/// can raise its interrupt.
pub(super) struct Scan {
    cycle: u32,
    /// Words up to the end of the packet, which then interrupts.
    left: usize,
    raises: bool,
}
impl Scan {
    /// The rest of an UNPACK from a row of the write cycle on, with some
    /// bits already here. Filled rows take no data.
    fn unpack(cycle: u32, code: u32, from: usize, rows: usize, bits: usize) -> usize {
        let (cl, wl) = cycle_lengths(cycle);
        let read = |n: usize| {
            if wl > cl {
                n / wl * cl + (n % wl).min(cl)
            } else {
                n
            }
        };
        let need = (read(from + rows) - read(from)) * unpack_shape(code).2;
        need.saturating_sub(bits).div_ceil(32)
    }

    /// Go through more of the stream. Return where such a word is.
    pub fn find(&mut self, data: &[u8]) -> Option<usize> {
        let stream = data.as_chunks::<4>().0;
        let mut at = 0;
        loop {
            let more = stream.len() - at;
            if self.left > more || self.left == more && !self.raises {
                self.left -= more;
                return None;
            }
            at += self.left;
            if self.raises {
                return Some(at.saturating_sub(1));
            }
            let code = u32::from_le_bytes(stream[at]);
            at += 1;
            self.raises = code >> 31 != 0;
            self.left = match code >> 24 & 127 {
                1 => {
                    self.cycle = code;
                    0
                }
                0x60.. => Self::unpack(self.cycle, code, 0, number(code) as usize, 0),
                _ => words(code) as usize,
            };
        }
    }
}

impl Vif {
    pub fn pending(&self) -> bool {
        self.queued != 0
    }
    pub fn space(&self, n: usize) -> usize {
        (32usize << n).saturating_sub(usize::from(self.queued))
    }
    pub fn enqueue(&mut self, n: usize, word: u32) -> bool {
        if self.space(n) == 0 {
            return false;
        }
        self.fifo.as_flattened_mut()[self.queued as usize] = word;
        self.queued += 1;
        true
    }
    pub fn dequeue(&mut self) -> u32 {
        let q = self.fifo.as_flattened_mut();
        let w = q[0];
        q.copy_within(1..usize::from(self.queued), 0);
        self.queued -= 1;
        w
    }

    fn micro_word<const C: usize>(&mut self, code: &mut [u8; C], word: u32) {
        let at = (self.addr % C) & !3;
        code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        self.addr += 4;
    }

    // Only whole quadwords belonging to this command. In fill mode
    // a row can be produced without consuming any source bits.
    pub fn payload_grants(&self) -> u32 {
        let op = self.code >> 24 & 127;
        if self.left == 0 || self.regs[0] & (1 << 10) != 0 {
            return 0;
        }
        if matches!(op, 0x4a | 0x50 | 0x51) {
            return (self.left - 1) / 4;
        }
        if op < 0x60 {
            return 0;
        }
        let (cl, wl) = cycle_lengths(self.regs[4]);
        if wl > cl {
            return 0;
        }
        let (_, _, need) = unpack_shape(self.code);
        // An exact end is safe unless the command can signal VIS.
        // Reserve one bit for an interrupting command so its final
        // word retires through complete() and the board sees the edge.
        let reserve = self.code >> 31;
        (self.left * need as u32).saturating_sub(self.bits as u32 + reserve) / 128
    }

    /// An interrupt command waits for the EE to cancel the stall.
    pub fn stalled(&self) -> bool {
        self.regs[0] & (1 << 10) != 0
    }

    /// The launch that holds up the stream interrupts as well.
    pub fn signals_launch(&self) -> bool {
        self.launching() && self.code >> 31 != 0 && self.regs[2] & 1 == 0
    }

    /// None if commands do not interrupt.
    pub fn scan(&self) -> Option<Scan> {
        let (cycle, rows) = (self.regs[4], self.left as usize);
        (self.regs[2] & 1 == 0).then(|| Scan {
            cycle,
            left: match self.code >> 24 & 127 {
                _ if self.launching() => 0,
                0x60.. => Scan::unpack(cycle, self.code, self.cycle, rows, self.bits),
                _ => rows,
            },
            raises: rows != 0 && self.code >> 31 != 0,
        })
    }

    /// Include only rows produced by this grant. A later grant checks
    /// the outstanding lead again before it writes more data.
    pub fn span(&self, bits: usize) -> (usize, usize) {
        if self.code >> 24 & 127 < 0x60 || self.left == 0 {
            return (0, 0);
        }
        let (cl, wl) = cycle_lengths(self.regs[4]);
        let data = (bits + self.bits) / unpack_shape(self.code).2;
        let rows = if cl < wl {
            // Finishing the CL-th input row immediately writes WL-CL
            // extra rows. The decoder normally stops between input rows.
            // Keep the full bound for a restored state inside a fill.
            if self.cycle >= cl {
                return (self.addr, self.left as usize);
            }
            data + (self.cycle + data) / cl * (wl - cl)
        } else {
            data
        };
        let rows = rows.min(self.left as usize);
        if rows == 0 {
            return (0, 0);
        }
        // No write occupies the gap after the final row.
        let gaps = (self.cycle + rows - 1) / wl;
        (self.addr, rows + gaps * cl.saturating_sub(wl))
    }

    /// Test the enclosing span first. Only examine individual runs if
    /// VU1 accessed that span and STCYCL leaves holes between the runs.
    pub fn conflicts<const C: usize, const D: usize>(
        &self,
        vu: &VuCore<C, D>,
        (mut start, mut len): (usize, usize),
    ) -> bool {
        if len == 0 || !vu.touched(start, len) {
            return false;
        }
        let (cl, wl) = cycle_lengths(self.regs[4]);
        if cl <= wl || self.cycle >= wl || self.cycle + len <= wl {
            return true;
        }
        let mut run = wl - self.cycle;
        loop {
            if vu.touched(start, run.min(len)) {
                return true;
            }
            let step = run + (cl - wl);
            if len <= step {
                return false;
            }
            start += step;
            len -= step;
            run = wl;
        }
    }

    // No new command, interrupt or launch can occur in this quadword.
    // A non-interrupting UNPACK may finish on its last bit.
    pub fn payload<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        gif: &mut Gif,
        gs: &mut Reference,
        data: u128,
    ) {
        if self.direct() {
            gif.push(gs, 2, self.packed | data << self.bits);
            self.packed = data.checked_shr(128 - self.bits as u32).unwrap_or(0);
            self.left -= 4;
        } else if self.code >> 24 & 127 == 0x4a {
            for i in 0..4 {
                self.micro_word(v.code_mut(), (data >> (i * 32)) as u32);
            }
            self.left -= 4;
        } else if !self.unpack_packet(v, data) {
            for i in 0..4 {
                self.unpack(v, (data >> (i * 32)) as u32);
            }
        }
        self.update_num();
    }

    /// As `payload` for each quadword of `data`.
    pub fn stream<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        gif: &mut Gif,
        gs: &mut Reference,
        data: &[u8],
    ) {
        if self.direct() && self.bits == 0 {
            gif.stream(gs, 2, data);
            self.left -= data.len() as u32 / 4;
            self.update_num();
            return;
        }
        if self.copy_rows(v, data) {
            self.update_num();
            return;
        }
        for &quad in data.as_chunks().0 {
            self.payload(v, gif, gs, u128::from_le_bytes(quad));
        }
    }

    // For contiguous V4-32 the vector memory layout is the source byte
    // stream, including any prefix carried across the previous DMA tag.
    // The caller has already limited the run to the available payload.
    fn copy_rows<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        data: &[u8],
    ) -> bool {
        if self.code >> 24 & 127 != 0x6c || self.regs[5] & 3 != 0 {
            return false;
        }
        let (cl, wl) = cycle_lengths(self.regs[4]);
        if cl != wl
            || self.cycle >= wl
            || data.len() < 32
            || data.len() > D
            || !data.len().is_multiple_of(16)
            || !self.bits.is_multiple_of(32)
            || self.packed >> self.bits != 0
        {
            return false;
        }
        let prefix = self.bits / 8;
        let at = self.addr * 16 % D;
        if prefix != 0 {
            v.data[at..at + prefix].copy_from_slice(&self.packed.to_le_bytes()[..prefix]);
            let mut tail = [0; 16];
            tail[..prefix].copy_from_slice(&data[data.len() - prefix..]);
            self.packed = u128::from_le_bytes(tail);
        }
        // At most one wrap, since the run fits in vector memory.
        let src = &data[..data.len() - prefix];
        let (end, start) = src.split_at(src.len().min(D - at - prefix));
        v.data[at + prefix..][..end.len()].copy_from_slice(end);
        v.data[..start.len()].copy_from_slice(start);
        let rows = data.len() / 16;
        self.addr += rows;
        self.left -= rows as u32;
        self.cycle = (self.cycle + rows) % wl;
        #[cfg(feature = "ps2-metrics")]
        {
            self.unpack_counts[1] += data.len() as u64 / 4;
        }
        true
    }

    // Consume a complete interior quadword, retaining the exact bit
    // residue. The grant excludes fill cycles, IRQs and command
    // boundaries. CL > WL still advances the destination across gaps.
    fn unpack_packet<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        data: u128,
    ) -> bool {
        let op = self.code >> 24;
        let mode = self.regs[5] & 3;
        let (cl, wl) = cycle_lengths(self.regs[4]);
        let (_, _, need) = unpack_shape(self.code);
        if self.bits >= need || matches!(op & 15, 3 | 7 | 11) {
            return false;
        }
        #[cfg(feature = "ps2-metrics")]
        {
            self.unpack_counts[1] += 4;
        }
        if mode == 0 && matches!(op & 31, 12 | 13) {
            // Unmasked V4-32 or V4-16 produces one or two rows. Any
            // prefix leaves the same number of bits for the next packet.
            let rows = if self.bits == 0 {
                data | std::mem::take(&mut self.packed)
            } else {
                let rows = self.packed | (data << self.bits);
                self.packed = data >> (128 - self.bits);
                rows
            };
            let unsigned = self.code & 0x4000 != 0;
            if op & 31 == 12 {
                self.emit_vector(v, rows.to_le_bytes(), cl, wl);
            } else {
                self.emit_vector(v, vector_bytes(half_words(rows as u64, unsigned)), cl, wl);
                self.emit_vector(
                    v,
                    vector_bytes(half_words((rows >> 64) as u64, unsigned)),
                    cl,
                    wl,
                );
            }
            return true;
        }
        // Packed V4-5 ignores STMOD.
        let mode = if op & 15 == 15 { 0 } else { mode };
        // Select once per packet. Plain vectors need no mask or
        // read-modify-write checks in the inner loop.
        if mode == 0 && op & 16 == 0 {
            self.packet_rows::<false, C, D>(v, data, need, (cl, wl), mode);
        } else {
            self.packet_rows::<true, C, D>(v, data, need, (cl, wl), mode);
        }
        true
    }

    #[inline(always)]
    fn emit_vector<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        bytes: [u8; 16],
        cl: usize,
        wl: usize,
    ) {
        let at = self.addr * 16 % D;
        v.data[at..at + 16].copy_from_slice(&bytes);
        self.advance_unpack(cl, wl);
    }

    #[inline(never)]
    fn packet_rows<const SELECT: bool, const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        data: u128,
        need: usize,
        (cl, wl): (usize, usize),
        mode: u32,
    ) {
        let op = self.code >> 24;
        let unsigned = self.code & 0x4000 != 0;
        let mut used = 0;
        while 128 - used + self.bits >= need {
            let f = self.packed | ((data >> used) << self.bits);
            used += need - self.bits;
            self.packed = 0;
            self.bits = 0;
            let xy = f as u64;
            let bytes = match op & 15 {
                12 => f.to_le_bytes(),
                8 => (f & (u128::MAX >> 32)).to_le_bytes(),
                4 => (u128::from(xy) | u128::from(xy) << 64).to_le_bytes(),
                kind => {
                    let lanes: [u32; 4] = match kind {
                        0 => [xy as u32; 4],
                        1 | 5 | 9 | 13 => {
                            // Like unpack(), expose padding in W only from the
                            // word that finished Z. Never look into the next word.
                            let word = match kind {
                                1 => u64::from(xy as u16) * 0x0001_0001_0001_0001,
                                5 => u64::from(xy as u32) * 0x0000_0001_0000_0001,
                                9 if used % 32 == 0 => xy & 0x0000_ffff_ffff_ffff,
                                _ => xy,
                            };
                            half_words(word, unsigned)
                        }
                        2 | 6 | 10 | 14 => {
                            let [x, y, z, w] = (xy as u32).to_le_bytes();
                            let bytes = match kind {
                                2 => [x; 4],
                                6 => [x, y, x, y],
                                10 if used % 32 == 0 => [x, y, z, 0],
                                _ => [x, y, z, w],
                            };
                            if unsigned {
                                bytes.map(u32::from)
                            } else {
                                bytes.map(|x| x as i8 as u32)
                            }
                        }
                        _ => [
                            (xy as u32 & 31) << 3,
                            (xy as u32 >> 5 & 31) << 3,
                            (xy as u32 >> 10 & 31) << 3,
                            (xy as u32 >> 15 & 1) << 7,
                        ],
                    };
                    vector_bytes(lanes)
                }
            };
            let at = self.addr * 16 % D;
            let dest = &mut v.data[at..at + 16];
            let index = self.cycle.min(3);
            let mask = if op & 16 != 0 {
                (self.regs[7] >> (8 * index)) as u8
            } else {
                0
            };
            if !SELECT || (mask == 0 && mode == 0) {
                dest.copy_from_slice(&bytes);
            } else if mode == 0 && mask & 15 == 0 {
                // X and Y come directly from the input. Z and W can
                // independently use input, ROW, COL or be protected.
                dest[..8].copy_from_slice(&bytes[..8]);
                for lane in 2..4 {
                    let src = match (mask >> (2 * lane)) & 3 {
                        0 => bytes.as_chunks::<4>().0[lane],
                        1 => self.regs[16 + lane].to_le_bytes(),
                        2 => self.regs[20 + index].to_le_bytes(),
                        _ => continue,
                    };
                    dest.as_chunks_mut::<4>().0[lane] = src;
                }
            } else {
                // Only input lanes can update ROW. The next vector in
                // this same quadword must see those writes.
                for (lane, dst) in dest.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *dst = match (mask >> (2 * lane)) & 3 {
                        0 => {
                            let input = u32::from_le_bytes(bytes.as_chunks::<4>().0[lane]);
                            let row = &mut self.regs[16 + lane];
                            let value = if mode == 1 || mode == 2 {
                                row.wrapping_add(input)
                            } else {
                                input
                            };
                            if mode >= 2 {
                                *row = value;
                            }
                            value.to_le_bytes()
                        }
                        1 => self.regs[16 + lane].to_le_bytes(),
                        2 => self.regs[20 + index].to_le_bytes(),
                        _ => continue,
                    };
                }
            }
            self.advance_unpack(cl, wl);
        }
        self.bits = 128 - used;
        self.packed = data.checked_shr(used as u32).unwrap_or(0);
    }

    fn advance_unpack(&mut self, cl: usize, wl: usize) {
        self.left -= 1;
        self.addr += 1;
        self.cycle += 1;
        if self.cycle == wl {
            self.cycle = 0;
            self.addr += cl.saturating_sub(wl)
        }
    }

    pub fn direct_blocked(&self, gif: &Gif) -> bool {
        self.direct() && !gif.direct_ready(self.code >> 24 & 127 == 0x51)
    }
    pub fn direct(&self) -> bool {
        self.left != 0 && matches!(self.code >> 24 & 127, 0x50 | 0x51)
    }
    /// A launch command waits for the previous microprogram, and then lets
    /// the stream continue beside the new one.
    pub fn launching(&self) -> bool {
        self.left != 0 && matches!(self.code >> 24 & 127, 0x14 | 0x15 | 0x17)
    }
    /// The next step of the stream needs the VU to have stopped. A flush
    /// holds up the command after it, an upload its own data.
    pub fn awaits_vu(&self) -> bool {
        match self.code >> 24 & 127 {
            0x10 | 0x11 | 0x13 => self.left == 0,
            0x14 | 0x15 | 0x17 | 0x4a => self.left != 0,
            _ => false,
        }
    }
    // MSCALF also waits for the packets that the last program kicked.
    fn awaits_gif(&self, gif: &Gif) -> bool {
        match self.code >> 24 & 127 {
            0x11 => self.left == 0 && gif.flush_pending(false),
            0x13 => self.left == 0 && gif.flush_pending(true),
            0x15 => self.left != 0 && gif.flush_pending(false),
            _ => false,
        }
    }
    pub fn waiting(&self, running: bool, gif: &Gif) -> bool {
        // VIS stalls the stream at the next word, including in the
        // middle of a DMA quadword, until the EE writes FBRST.STC.
        self.stalled() || running && self.awaits_vu() || self.awaits_gif(gif)
    }
    /// VIFn_STAT. The command is still being decoded (VPS) while it waits
    /// for the microprogram (VEW) or the GIF (VGW).
    pub fn status(&self, running: bool, gif: &Gif) -> u32 {
        self.regs[0]
            | if running && self.awaits_vu() {
                2 | 1 << 2
            } else if self.awaits_gif(gif) {
                2 | 1 << 3
            } else if self.launching() || self.stalled() && self.pending() {
                2
            } else if self.left != 0 && self.code >> 24 & 127 >= 0x60 {
                1 // UNPACK is waiting for data.
            } else {
                0
            }
    }
    pub fn launch<const C: usize, const D: usize>(&mut self, v: &mut VuCore<C, D>) {
        if super::debug_env("OBELISK_PS2_VU") {
            let top = self.regs[14] as u16;
            eprintln!(
                "VIF launch {:#010x} pc={:#x} running={} top={top:#x} data={:032x} vi={:04x?}",
                self.code,
                v.pc,
                v.running,
                v.quad(top),
                v.vi
            );
        }
        if cfg!(any(test, feature = "ps2-debug")) {
            self.launches = self.launches.wrapping_add(1);
            self.kicks = 0;
        }
        v.itop = self.regs[9] as u16;
        v.top = self.regs[14] as u16;
        self.regs[15] = v.top as u32;
        self.regs[10] = v.itop as u32;
        self.regs[0] ^= 128;
        self.regs[14] = (self.regs[13] & 1023)
            + if self.regs[0] & 128 != 0 {
                self.regs[12] & 1023
            } else {
                0
            };
        v.start(if self.code >> 24 & 127 == 0x17 {
            v.pc
        } else {
            self.code as u16
        });
        self.left = 0;
        self.complete();
    }
    /// Decode one word. `running` is the state of the VU on the board, which
    /// can be ahead of its clock.
    pub fn word<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        running: bool,
        gif: &mut Gif,
        gs: &mut Reference,
        w: u32,
    ) {
        self.decode(v, running, gif, Some(gs), w);
    }

    /// Predict only supported data and launch commands. Leave program
    /// changes to the board. DIRECT data has no effect on VU memory.
    pub fn preview(&mut self, vu: &mut cpu_r5900::Vu1, gif: &mut Gif, w: u32) -> bool {
        let op = (if self.left == 0 { w } else { self.code }) >> 24 & 127;
        if self.stalled()
            || !matches!(op, 0..=7 | 0x10 | 0x11 | 0x13..=0x15 | 0x17 | 0x20 | 0x30 | 0x31 | 0x50 | 0x51 | 0x60..=0x7f)
            || op >= 0x60 && matches!(op & 15, 3 | 7 | 11)
        {
            return false;
        }
        self.decode(vu, false, gif, None, w);
        true
    }

    fn decode<const C: usize, const D: usize>(
        &mut self,
        v: &mut VuCore<C, D>,
        running: bool,
        gif: &mut Gif,
        gs: Option<&mut Reference>,
        w: u32,
    ) {
        // Only the EE can write past a command that holds up the stream.
        if self.launching() {
            self.launch(v);
        }
        if self.left == 0 {
            self.code = w;
            self.regs[8] = w;
            let imm = w & 65535;
            self.addr = 0;
            self.bits = 0;
            self.packed = 0;
            self.cycle = 0;
            match w >> 24 & 127 {
                1 => self.regs[4] = imm,
                2 => {
                    self.regs[12] = imm & 1023;
                    self.regs[14] = self.regs[13];
                    self.regs[0] &= !(1 << 7)
                }
                3 => self.regs[13] = imm & 1023,
                4 => self.regs[9] = imm & 1023,
                5 => self.regs[5] = imm & 3,
                6 => gif.mask = imm & 0x8000 != 0,
                7 => {
                    self.regs[3] = imm;
                    self.regs[0] |= 1 << 6;
                }
                0x14 | 0x15 | 0x17 => {
                    self.left = 1;
                    if !self.waiting(running, gif) {
                        self.launch(v);
                    }
                    return;
                }
                0x4a => {
                    self.addr = imm as usize * 8;
                    self.left = words(w)
                }
                0x60..=0x7f => {
                    if matches!(w >> 24 & 15, 3 | 7 | 11) {
                        emu_common::probe::gap("VIF-UNPACK-format", w >> 24 & 15);
                    }
                    self.addr = (imm & 1023) as usize
                        + if imm & 0x8000 != 0 {
                            self.regs[14] as usize & 1023
                        } else {
                            0
                        };
                    self.left = number(w)
                }
                op => {
                    if !matches!(
                        op,
                        0 | 0x10 | 0x11 | 0x13 | 0x20 | 0x30 | 0x31 | 0x50 | 0x51
                    ) {
                        emu_common::probe::gap("VIF-command", op);
                    }
                    self.left = words(w);
                }
            }
        } else {
            let op = self.code >> 24 & 127;
            match op {
                0x20 => self.regs[7] = w,
                0x30 | 0x31 => {
                    self.regs[16 + (op as usize & 1) * 4 + (4 - self.left.min(4)) as usize] = w
                }
                0x4a => {
                    self.micro_word(v.code_mut(), w);
                    #[cfg(feature = "ps2-debug")]
                    if self.left == 1 && super::debug_env("OBELISK_PS2_MPG") {
                        let first = (self.code as usize & 65535) % (C / 8);
                        let count = ((self.code as usize >> 16).wrapping_sub(1) & 255) + 1;
                        let pairs = v.code().as_chunks::<8>().0;
                        eprintln!("MPG bytes={C} first={first:#x} count={count}");
                        for i in 0..count {
                            let pc = (first + i) % pairs.len();
                            let pair = u64::from_le_bytes(pairs[pc]);
                            eprintln!("MPG {pc:03x} {pair:016x}");
                        }
                    }
                }
                0x50 | 0x51 => {
                    self.packed |= (w as u128) << self.bits;
                    self.bits += 32;
                    if self.bits == 128 {
                        if let Some(gs) = gs {
                            gif.push(gs, 2, self.packed);
                        }
                        self.bits = 0;
                        self.packed = 0
                    }
                }
                0x60..=0x7f => {
                    self.unpack(v, w);
                    self.complete();
                    return;
                }
                _ => (),
            }
            self.left -= 1;
        }
        self.complete()
    }
    fn update_num(&mut self) {
        // Track a full 256 rows for VIF1. VIF0 masks the upper bit
        // when the EE reads NUM.
        self.regs[6] = if self.code >> 24 & 127 >= 0x60 {
            self.left
        } else {
            self.left & 255
        };
    }
    fn complete(&mut self) {
        self.update_num();
        if self.left == 0 && self.code >> 31 != 0 && self.regs[2] & 1 == 0 {
            self.irq = true;
            self.regs[0] |= 1 << 11;
            // MARK can signal without stopping the following transfer.
            if self.code >> 24 & 127 != 7 {
                self.regs[0] |= 1 << 10;
            }
        }
    }
    fn unpack<const C: usize, const D: usize>(&mut self, v: &mut VuCore<C, D>, word: u32) {
        #[cfg(feature = "ps2-metrics")]
        {
            self.unpack_counts[0] += 1;
        }
        let op = self.code >> 24;
        let (n, size, need) = unpack_shape(self.code);
        let (cl, wl) = cycle_lengths(self.regs[4]);
        self.packed |= (word as u128) << self.bits;
        self.bits += 32;
        while self.left != 0 {
            let fill = self.cycle >= cl && wl > cl;
            if !fill && self.bits < need {
                break;
            }
            for lane in 0..4 {
                let mask = if op & 16 != 0 {
                    self.regs[7] >> (8 * self.cycle.min(3) + lane * 2) & 3
                } else {
                    0
                };
                if mask == 3 {
                    continue;
                }
                let row = self.regs[16 + lane];
                let value = if size == 4 {
                    if lane == 3 {
                        ((self.packed >> 15) & 1) as u32 * 128
                    } else {
                        ((self.packed >> (5 * lane)) as u32 & 31) << 3
                    }
                } else {
                    // V3 has no defined W. Use the padding bits already
                    // present in the input word, zero when none remain.
                    // Only S and V2 repeat their first component.
                    let component = if n == 3 { lane } else { lane % n };
                    let value = (self.packed >> (size * component)) as u32;
                    if self.code & 0x4000 != 0 {
                        value & (u32::MAX >> (32 - size))
                    } else {
                        (((value << (32 - size)) as i32) >> (32 - size)) as u32
                    }
                };
                let value = match mask {
                    1 => row,
                    2 => self.regs[20 + self.cycle.min(3)],
                    _ if fill => row,
                    _ if self.regs[5] & 3 == 3 && size != 4 => {
                        self.regs[16 + lane] = value;
                        value
                    }
                    _ if self.regs[5] & 3 != 0 && size != 4 => {
                        let sum = row.wrapping_add(value);
                        if self.regs[5] & 3 == 2 {
                            self.regs[16 + lane] = sum
                        }
                        sum
                    }
                    _ => value,
                };
                let at = (self.addr * 16 + lane * 4) % D;
                v.data[at..at + 4].copy_from_slice(&value.to_le_bytes())
            }
            if !fill {
                self.packed = self.packed.checked_shr(need as u32).unwrap_or(0);
                self.bits -= need
            }
            self.advance_unpack(cl, wl);
        }
        if self.left == 0 {
            self.packed = 0;
            self.bits = 0
        }
    }
}

#[test]
fn unpack_handles_widths_masks_stride_and_fill() {
    let mut vif = Vif::default();
    let mut vu = cpu_r5900::Vu1::default();
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    for form in 0..16 {
        let mut send = |w| vif.word(&mut vu, false, &mut gif, &mut gs, w);
        send(0x60014000 | form << 24);
        let count = (form >> 2) + 1;
        let width = 32u32 >> (form & 3);
        let words = if width == 4 {
            1
        } else {
            (count * width).div_ceil(32)
        };
        for _ in 0..words {
            send(u32::MAX);
        }
        let mut expected = if width == 4 {
            [248, 248, 248, 128]
        } else {
            [u32::MAX >> (32 - width); 4]
        };
        if count == 3 && width == 32 {
            expected[3] = 0;
        }
        assert_eq!(
            vu.quad(0),
            expected
                .iter()
                .rev()
                .fold(0u128, |v, &x| v << 32 | x as u128)
        );
        assert_eq!(vif.left, 0);
    }
    vu.data.fill(0);
    for w in [0x01000102, 0x62020000, 0x80ff] {
        vif.word(&mut vu, false, &mut gif, &mut gs, w)
    }
    assert_eq!(vu.quad(0), u128::MAX);
    assert_eq!(vu.quad(1), 0);
    assert_eq!(vu.quad(2) as u32, 0xffffff80);
    for w in [
        0x01000201, 0x30000000, 1, 2, 3, 4, 0x20000000, 0x000000c4, 0x70020000, 9,
    ] {
        vif.word(&mut vu, false, &mut gif, &mut gs, w)
    }
    assert_eq!(vu.quad(0), 0xffffffff_00000009_00000002_00000009);
    assert_eq!(vu.quad(1), 0x00000004_00000003_00000002_00000001);
}

#[test]
fn contiguous_v4_rows_wrap_and_keep_the_word_prefix() {
    for prefix in 0..4 {
        for cycle in [0, 0x0101, 0x0303, 0x0700] {
            let mut packet = Vif {
                code: 0xec00_0000,
                addr: 1021,
                left: 23,
                ..Vif::default()
            };
            packet.regs[4] = cycle;
            let mut fast = cpu_r5900::Vu1::default();
            for i in 0..prefix {
                packet.unpack(&mut fast, 0xf0e0d0a0 + i);
            }
            let mut scalar = packet.clone();
            let mut slow = cpu_r5900::Vu1::default();
            for n in [2, 5, 9] {
                let bytes: Vec<_> = (0..n * 16).map(|i| (i * 37 + n) as u8).collect();
                assert!(packet.payload_grants() >= n);
                assert!(packet.copy_rows(&mut fast, &bytes));
                for &word in bytes.as_chunks().0 {
                    scalar.unpack(&mut slow, u32::from_le_bytes(word));
                }
                assert!(fast.data == slow.data);
                let cursor = |v: &Vif| (v.addr, v.cycle, v.left, v.bits, v.packed);
                assert_eq!(cursor(&packet), cursor(&scalar));
            }
            packet.regs[4] = 0x0203;
            assert!(!packet.copy_rows(&mut fast, &[1; 32]));
        }
    }
}

#[test]
fn unpack_packets_preserve_mask_sources_and_v3_padding_at_word_boundaries() {
    // Retain the previous lane, select row/column or write input. Rotate the
    // selectors with the cycle and wrap the destination through quadword 0.
    for op in [
        0x74, 0x75, 0x78, 0x7c, 0x7d, 0x7e, 0x7f, 0x6c, 0x6d, 0x69, 0x79, 0x6a, 0x7a,
    ] {
        for unsigned in [0, 0x4000] {
            for prefix in 0..4 {
                let mut packet = Vif {
                    code: (op << 24) | unsigned,
                    left: 128,
                    addr: 1022,
                    ..Vif::default()
                };
                packet.regs[4] = 0x0406;
                packet.regs[7] = 0x39_4e_93_e4;
                packet.regs[16..24].copy_from_slice(&[11, 12, 13, 14, 21, 22, 23, 24]);
                let mut fast = cpu_r5900::Vu1::default();
                fast.data.fill(0xa5);
                let mut slow = cpu_r5900::Vu1::default();
                slow.data.fill(0xa5);
                let mut scalar = packet.clone();
                for i in 0..prefix {
                    packet.unpack(&mut fast, 0xd2bb_ab91 + i);
                    scalar.unpack(&mut slow, 0xd2bb_ab91 + i);
                }
                for i in 0..6 {
                    let data = 0x9d8283af_90fedc88_1122ba6f_f1c9dd83u128 + i;
                    assert!(packet.payload_grants() > 0);
                    assert!(packet.unpack_packet(&mut fast, data), "op={op:#x}");
                    for j in 0..4 {
                        scalar.unpack(&mut slow, (data >> (j * 32)) as u32);
                    }
                    assert!(
                        fast.data == slow.data,
                        "op={op:#x} prefix={prefix} quad={i}"
                    );
                    let cursor = |v: &Vif| (v.addr, v.cycle, v.left, v.bits, v.packed);
                    assert_eq!(cursor(&packet), cursor(&scalar));
                    assert_eq!(packet.regs, scalar.regs);
                }
            }
        }
    }
}

#[test]
fn packet_offsets_and_row_updates_only_affect_data_lanes() {
    // Four different selectors per row, then a full row of data.
    // Cross the end of memory and reuse ROW in the next write cycle.
    for op in 0x60..=0x7f {
        if matches!(op & 15, 3 | 7 | 11) {
            continue;
        }
        // With X and Y from the input, exercise all 16 pairs of
        // selectors for Z and W as well.
        for (mode, mask) in (0..4).map(|m| (m, 0x00_4e_93_e4)).chain([
            (0, 0x30_20_10_00),
            (0, 0x70_60_50_40),
            (0, 0xb0_a0_90_80),
            (0, 0xf0_e0_d0_c0),
        ]) {
            for unsigned in [0, 0x4000] {
                let mut packet = Vif {
                    code: (op << 24) | unsigned,
                    left: 128,
                    addr: 1023,
                    ..Vif::default()
                };
                packet.regs[4] = 0x0405;
                packet.regs[5] = mode;
                packet.regs[7] = mask;
                packet.regs[16..24].copy_from_slice(&[
                    u32::MAX,
                    0x8000_0000,
                    0x7fff_ffff,
                    0xffff_ffec,
                    31,
                    32,
                    33,
                    34,
                ]);
                let mut fast = cpu_r5900::Vu1::default();
                fast.data.fill(0x83);
                let mut slow = cpu_r5900::Vu1::default();
                slow.data.fill(0x83);
                let mut scalar = packet.clone();
                for i in 0..6 {
                    let data = 0x8081_ff03_9234_0005_7fff_ffff_0080_4001u128 + i;
                    assert!(packet.payload_grants() > 0);
                    assert!(
                        packet.unpack_packet(&mut fast, data),
                        "op={op:#x} mode={mode}"
                    );
                    for j in 0..4 {
                        scalar.unpack(&mut slow, (data >> (j * 32)) as u32);
                    }
                    assert!(fast.data == slow.data, "op={op:#x} mode={mode} packet={i}");
                    assert_eq!(packet.regs, scalar.regs);
                    let cursor = |v: &Vif| (v.addr, v.cycle, v.left, v.bits, v.packed);
                    assert_eq!(cursor(&packet), cursor(&scalar));
                }
            }
        }
    }
}

#[test]
fn unpack_final_grant_stops_at_the_next_command() {
    // Five V4-32 rows finish on the last bit, with no interrupt.
    let mut v = Vif {
        code: 0x6c05_0000,
        left: 5,
        ..Vif::default()
    };
    assert_eq!(v.payload_grants(), 5);
    // Keep the last grant separate when it can signal VIS.
    v.code |= 1 << 31;
    assert_eq!(v.payload_grants(), 4);
    v.code &= !(1 << 31);
    v.bits = 32;
    assert_eq!(v.payload_grants(), 4); // next opcode in the last word
    v.bits = 0;
    v.regs[4] = 0x0201;
    assert_eq!(v.payload_grants(), 0); // fill
    v.regs[4] = 0x0102;
    v.regs[0] = 1 << 10;
    assert_eq!(v.payload_grants(), 0); // stalled
    v.regs[0] = 0;
    // Two V3-32 rows with two words already buffered leave exactly
    // four input words. Three V3-8 rows would fit in a single quadword
    // with space for another command.
    v.code = 0x6802_0000;
    v.left = 2;
    v.bits = 64;
    assert_eq!(v.payload_grants(), 1);
    v.code = 0x6a03_0000;
    v.left = 3;
    v.bits = 0;
    assert_eq!(v.payload_grants(), 0);
}

#[test]
fn payload_grants_match_single_words_through_partial_packets() {
    use emu_common::state::{State, Stream};
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    // V3 data may be split across quadwords. Exercise all widths,
    // masking, row updates, strided writes and wrapping MPG uploads.
    for op in (0x60..=0x7f).chain(0xe0..=0xff).chain([0xca]) {
        for (mode, flag) in [(1, 0), (2, 0), (3, 0x4000), (0, 0), (0, 0x4000)] {
            for prefix in 0..4 {
                let mut a = Vif::default();
                let mut b = Vif::default();
                let mut va = cpu_r5900::Vu1::default();
                let mut vb = cpu_r5900::Vu1::default();
                for (v, vu) in [(&mut a, &mut va), (&mut b, &mut vb)] {
                    v.regs[4] = 0x0203;
                    v.regs[5] = mode;
                    v.regs[7] = 0xe41b00e4;
                    v.word(vu, false, &mut gif, &mut gs, op << 24 | 0x008007ff | flag);
                    for i in 0..prefix {
                        v.word(vu, false, &mut gif, &mut gs, 0xabcdef00 + i);
                    }
                }
                let n = a.payload_grants();
                assert!(n > 0);
                for i in 0..n {
                    let word = 0x7f33cc55_39ca80f5_11223344_d098bcefu128 + u128::from(i);
                    a.payload(&mut va, &mut gif, &mut gs, word);
                    for j in 0..4 {
                        b.word(&mut vb, false, &mut gif, &mut gs, (word >> (j * 32)) as u32);
                    }
                    assert_eq!(a.payload_grants(), n - i - 1);
                    assert!(!b.irq);
                }
                let snapshot = |v: &mut Vif| {
                    let mut bytes = [0; 256];
                    v.state(&mut Stream::Write(&mut bytes)).unwrap();
                    bytes
                };
                assert_eq!(snapshot(&mut a), snapshot(&mut b));
                assert!(va.data == vb.data && va.code() == vb.code());
                // Only a partial or interrupting tail still needs
                // individual words. Never eat the following MARK.
                for _ in 0..4 {
                    if a.left == 0 {
                        break;
                    }
                    a.word(&mut va, false, &mut gif, &mut gs, 0);
                }
                assert_eq!(a.left, 0);
                assert_eq!(a.irq, op & 0x80 != 0);
                if !a.irq {
                    a.word(&mut va, false, &mut gif, &mut gs, 0x8700_4567);
                    assert_eq!(a.regs[3], 0x4567);
                    assert!(a.irq);
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) struct Random(pub u32);
#[cfg(test)]
impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        ((u64::from(self.next()) * n as u64) >> 32) as usize
    }
    /// A command that may stand anywhere. Some of them interrupt, and some
    /// take the following words.
    pub fn command(&mut self) -> u32 {
        const CODES: [u32; 11] = [
            0, 0x80000000, 0x87000000, 0x8000033c, 0x01000102, 0x04000001, 0x10000000, 0x17000000,
            0x20000000, 0x30000000, 0x6c020010,
        ];
        CODES[self.below(11)]
    }
}

/// Random commands, each with its data, and the words that interrupt. The
/// data looks like commands as well. `visit` sees the VIF before each word.
#[cfg(test)]
pub(super) fn packets(
    random: &mut Random,
    unit: usize,
    len: usize,
    mut visit: impl FnMut(&Vif),
) -> (Vec<u32>, Vec<usize>) {
    let (mut vif, mut gif) = (Vif::default(), Gif::default());
    let mut vu = Box::<cpu_r5900::Vu1>::default();
    let mut gs = Reference::new().unwrap();
    let (mut stream, mut raises) = (vec![], vec![]);
    for at in 0..len {
        visit(&vif);
        let left = vif.left;
        let w = match vif.code >> 24 & 127 {
            _ if left == 0 => {
                // VIF0 has neither a GIF path nor a double buffer.
                let codes = [
                    0, 1, 1, 4, 5, 7, 0x10, 0x14, 0x17, 0x20, 0x30, 0x31, 0x4a, 0x60, 0x60, 0x60,
                    2, 3, 0x11, 0x13, 0x15, 0x50,
                ];
                let op = codes[random.below(if unit == 0 { 16 } else { 22 })];
                let few = 1 + random.below(9) as u32;
                let any = random.next();
                let command = match op {
                    // A length of zero stands for 256.
                    1 => op << 24 | ((any >> 8 & 0xffff) % 6) << 8 | ((any & 255) % 6),
                    0x4a => op << 24 | few << 16 | any & 511,
                    0x50 => (op | any & 1) << 24 | few,
                    0x60 => {
                        let rows = if any >> 27 == 0 { 0 } else { few };
                        (op | any >> 20 & 31) << 24 | rows << 16 | any & 0xc3ff
                    }
                    _ => op << 24 | any & 511,
                };
                command | u32::from(random.below(8) == 0) << 31
            }
            // Pairs of NOPs that end a program, and empty GIF packets.
            0x4a => [0x400002ff, 0x8000033c][usize::from(left % 2 == 0)],
            0x50 | 0x51 => u32::from(left % 4 == 0) << 15,
            _ => random.command(),
        };
        stream.push(w);
        vif.word(&mut vu, false, &mut gif, &mut gs, w);
        if std::mem::take(&mut vif.irq) {
            raises.push(at);
            vif.regs[0] &= !(3 << 10);
        }
    }
    (stream, raises)
}

#[test]
fn a_scan_finds_the_next_word_that_interrupts() {
    let mut random = Random(1);
    let mut found = 0;
    for _ in 0..60 {
        let mut scans = vec![];
        let (stream, raises) = packets(&mut random, 1, 500, |vif| scans.push(vif.scan().unwrap()));
        let bytes: Vec<_> = stream.iter().flat_map(|w| w.to_le_bytes()).collect();
        for (from, mut scan) in scans.into_iter().enumerate() {
            let expected = raises.iter().copied().find(|&at| at >= from);
            let mut at = from;
            let mut word = None;
            while at < stream.len() && word.is_none() {
                let end = (at + 1 + random.below(30)).min(stream.len());
                word = scan.find(&bytes[4 * at..4 * end]).map(|n| at + n);
                at = end;
            }
            assert_eq!(word, expected, "from {from}");
            found += u32::from(word.is_some());
        }
    }
    assert!(found > 20000, "{found}");
}

#[test]
fn zero_cl_restarts_the_mask_without_advancing_over_a_gap() {
    let mut vif = Vif::default();
    let mut vu = cpu_r5900::Vu1::default();
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    for word in [
        0x01000200, 0x20000000, 0xaaaaaaaa, 0x31000000, 1, 2, 3, 4, 0x70040000, 0, 0, 0, 0,
    ] {
        vif.word(&mut vu, false, &mut gif, &mut gs, word);
    }
    for (i, want) in [1, 2, 1, 2].into_iter().enumerate() {
        assert_eq!(vu.quad(i as u16) as u32, want);
    }
}

#[test]
fn unpack_reports_full_num_and_payload_wait_until_data_arrives() {
    let mut vif = Vif::default();
    let mut vu = cpu_r5900::Vu1::default();
    let mut gif = Gif::default();
    let mut gs = Reference::new().unwrap();
    vif.word(&mut vu, false, &mut gif, &mut gs, 0x68000000);
    assert_eq!(vif.status(false, &gif) & 3, 1);
    assert_eq!(vif.regs[6], 256);
    for word in [1, 2, 3] {
        vif.word(&mut vu, false, &mut gif, &mut gs, word);
    }
    assert_eq!(vu.quad(0), 0x00000000_00000003_00000002_00000001);
    assert_eq!(vif.regs[6], 255);
    for _ in 0..255 * 3 {
        vif.word(&mut vu, false, &mut gif, &mut gs, 0);
    }
    assert_eq!(vif.status(false, &gif) & 3, 0);
    assert_eq!(vif.regs[6], 0);
}

#[test]
fn unpack_span_covers_only_rows_ready_from_the_input() {
    let mut vif = Vif {
        code: 0x6c100040,
        left: 16,
        addr: 64,
        ..Vif::default()
    };
    assert_eq!(vif.span(32), (0, 0));
    assert_eq!(vif.span(256), (64, 2));
    vif.bits = 96;
    assert_eq!(vif.span(32), (64, 1));
    vif.regs[4] = 0x0205;
    assert_eq!(vif.span(256), (64, 2));
    assert_eq!(vif.span(288), (64, 6));
    vif.cycle = 1;
    assert_eq!(vif.span(256), (64, 5));
    vif.regs[4] = 0x0502;
    assert_eq!(vif.span(32), (64, 4));
    assert_eq!(vif.span(31), (0, 0));
    assert_eq!(vif.span(288), (64, 9));
    assert_eq!(vif.span(1024), (64, 16));
}

#[test]
fn stalled_words_are_bounded_and_survive_snapshot_restore_in_order() {
    use emu_common::state::{State, Stream};
    for n in 0..2 {
        let mut vif = Vif::default();
        let cap = 32 << n;
        for i in 0..cap {
            assert!(vif.enqueue(n, i));
        }
        assert!(!vif.enqueue(n, 99));
        let mut data = [0; 512];
        let mut write = Stream::Write(&mut data);
        vif.state(&mut write).unwrap();
        let len = 512 - write.remaining();
        let mut copy = Vif::default();
        copy.state(&mut Stream::Read(&data[..len])).unwrap();
        for i in 0..cap {
            assert_eq!(copy.dequeue(), i);
        }
        assert!(!copy.pending());
        assert!(copy.state(&mut Stream::Read(&data[..len - 1])).is_err());
    }
}
