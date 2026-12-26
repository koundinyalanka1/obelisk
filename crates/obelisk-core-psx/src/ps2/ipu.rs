//! Image processing unit: the MPEG-2 macroblock decoder behind the EE's
//! 0x10002000 registers, fed by DMA channel 4 and drained by channel 3.
//!
//! Input moves from an 8-quadword FIFO into a two-quadword window that the
//! bit reader walks. IPU_BP shows that split, and libmpeg rewinds a
//! suspended transfer by the quadwords both still hold. Commands decode one
//! symbol at a time and wait wherever input runs out, so any DMA chunking
//! resumes exactly. Output stages one macroblock at a time, and a command
//! completes once what is left fits the 8-quadword output FIFO.
#[cfg(test)]
mod tests;
mod vlc;

use crate::devices::mdec::transform::ZIGZAG;
use vlc::{Cursor, INTRA};

const ECD: u32 = 1 << 14;
const SCD: u32 = 1 << 15;
/// IDP, AS, IVF, QST, MP1 and PCT.
const MODES: u32 = 0x07f3_0000;
const ALTERNATE_SCAN: u32 = 1 << 20;
const IVF: u32 = 1 << 21;
const QST: u32 = 1 << 22;
const MP1: u32 = 1 << 23;
/// Macroblock flag beside the VLC ones: field DCT.
const FIELD: u8 = 0x20;

// Command phases.
const IDLE: u8 = 0;
const HEADER: u8 = 1;
const BLOCK: u8 = 2;
const COEFFICIENT: u8 = 3;
const OUTPUT: u8 = 4;
const ADDRESS: u8 = 5;
const START: u8 = 6;
const SCAN: u8 = 7;
const TOP: u8 = 8;
const VDEC: u8 = 9;
const FDEC: u8 = 10;
const MATRIX: u8 = 11;
const CLUT: u8 = 12;
const GATHER: u8 = 13;
const CONVERT: u8 = 14;
const DRAIN: u8 = 15;

const ALTERNATE: [usize; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19,
    27, 34, 42, 50, 58, 35, 43, 51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53,
    61, 22, 30, 7, 15, 23, 31, 38, 46, 54, 62, 39, 47, 55, 63,
];
const NONLINEAR: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64,
    72, 80, 88, 96, 104, 112,
];
/// The MPEG-2 default intra matrix in raster order.
const DEFAULT_INTRA: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34, 34, 38,
    22, 22, 26, 27, 29, 34, 37, 40, 22, 26, 27, 29, 32, 35, 40, 48, 26, 27, 29, 32, 35, 40, 48, 58,
    26, 27, 29, 34, 38, 46, 56, 69, 27, 29, 35, 38, 46, 56, 69, 83,
];
const DITHER: [[i32; 4]; 4] = [
    [-4, 0, -3, 1],
    [2, -2, 3, -1],
    [-3, 1, -4, 0],
    [3, -1, 2, -2],
];
/// 4096 c(k) cos((2n + 1) k pi / 16), with c(0) = 1/sqrt(2).
const COSINE: [[i32; 8]; 8] = [
    [2896, 2896, 2896, 2896, 2896, 2896, 2896, 2896],
    [4017, 3406, 2276, 799, -799, -2276, -3406, -4017],
    [3784, 1567, -1567, -3784, -3784, -1567, 1567, 3784],
    [3406, -799, -4017, -2276, 2276, 4017, 799, -3406],
    [2896, -2896, -2896, 2896, 2896, -2896, -2896, 2896],
    [2276, -4017, 799, 3406, -3406, -799, 4017, -2276],
    [1567, -3784, 3784, -1567, -1567, 3784, -3784, 1567],
    [799, -2276, 3406, -4017, 4017, -3406, 2276, -799],
];

enum Flow {
    Next,
    Wait,
    Done,
}
enum Unit<T> {
    Ready(T),
    Wait,
    Bad,
}

pub(super) struct Ipu {
    #[cfg(feature = "ps2-metrics")]
    pub(super) macroblocks: u64,
    fifo: [u128; 8],
    head: u8,
    ifc: u8,
    /// Big-endian: bit 127 of the first quadword is the next stream bit
    /// once `bp` is 0.
    window: [u128; 2],
    fp: u8,
    bp: u8,
    out: [u8; 1024],
    out_pos: u16,
    out_end: u16,
    command: u32,
    data: u32,
    top: u32,
    /// ECD, SCD and the mode fields. The rest of IPU_CTRL is derived.
    ctrl: u32,
    busy: bool,
    data_busy: bool,
    top_busy: bool,
    phase: u8,
    /// FB bits still to skip before the command proper starts.
    skip: u8,
    cbp: u8,
    modes: u8,
    quant: u8,
    dc: [i16; 3],
    block: u8,
    pos: u8,
    increment: u16,
    /// Matrix or CLUT bytes read, or macroblocks converted.
    count: u16,
    gathered: u16,
    coef: [i16; 64],
    /// Decoded macroblock: 16x16 Y, then 8x8 Cb and Cr.
    mb: [i16; 384],
    raw: [u8; 1024],
    intra_matrix: [u8; 64],
    inter_matrix: [u8; 64],
    clut: [u16; 16],
    threshold: [u16; 2],
    pub irq: bool,
}
emu_common::state_fields!(
    Ipu,
    fifo,
    head,
    ifc,
    window,
    fp,
    bp,
    out,
    out_pos,
    out_end,
    command,
    data,
    top,
    ctrl,
    busy,
    data_busy,
    top_busy,
    phase,
    skip,
    cbp,
    modes,
    quant,
    dc,
    block,
    pos,
    increment,
    count,
    gathered,
    coef,
    mb,
    raw,
    intra_matrix,
    inter_matrix,
    clut,
    threshold,
    irq;
    |i| i.head < 8
        && i.ifc <= 8
        && i.fp <= 2
        && i.bp < 128
        && i.out_pos <= i.out_end
        && i.out_end <= 1024
        && i.out_pos.is_multiple_of(16)
        && i.out_end.is_multiple_of(16)
        && i.phase <= DRAIN
        && (i.phase == IDLE) != i.busy
        && i.skip < 64
        && i.block <= 6
        && (i.phase != COEFFICIENT || i.block < 6)
        && i.pos <= 64
        && i.count <= 2048
        && (i.phase != MATRIX || i.count < 64)
        && (i.phase != CLUT || i.count < 32)
        && i.gathered <= 1024
        && i.gathered.is_multiple_of(16)
        && i.quant <= 112
        && i.coef.iter().all(|c| (-2048..=2047).contains(c))
        && i.ctrl & !(MODES | ECD | SCD) == 0
        && i.ctrl >> 16 & 3 != 3
);
impl Default for Ipu {
    fn default() -> Self {
        Self {
            #[cfg(feature = "ps2-metrics")]
            macroblocks: 0,
            fifo: [0; 8],
            head: 0,
            ifc: 0,
            window: [0; 2],
            fp: 0,
            bp: 0,
            out: [0; 1024],
            out_pos: 0,
            out_end: 0,
            command: 0,
            data: 0,
            top: 0,
            ctrl: 0,
            busy: false,
            data_busy: false,
            top_busy: false,
            phase: IDLE,
            skip: 0,
            cbp: 0,
            modes: 0,
            quant: 0,
            dc: [128; 3],
            block: 0,
            pos: 0,
            increment: 0,
            count: 0,
            gathered: 0,
            coef: [0; 64],
            mb: [0; 384],
            raw: [0; 1024],
            intra_matrix: DEFAULT_INTRA,
            inter_matrix: [16; 64],
            clut: [0; 16],
            threshold: [0; 2],
            irq: false,
        }
    }
}

impl Ipu {
    /// IPU_CMD, IPU_CTRL, IPU_BP or IPU_TOP. Writing IPU_CMD issues a command.
    pub fn reg(&mut self, r: usize, write: Option<u32>) -> u64 {
        match (r, write) {
            (0, Some(v)) => self.issue(v),
            (1, Some(v)) => self.control(v),
            _ => {}
        }
        match r {
            0 => u64::from(self.data) | u64::from(self.data_busy) << 63,
            1 => u64::from(
                self.ctrl
                    | u32::from(self.ifc)
                    | ((self.pending() / 16).min(8) as u32) << 4
                    | u32::from(self.cbp) << 8
                    | u32::from(self.busy) << 31,
            ),
            2 => u64::from(self.bp) | u64::from(self.ifc) << 8 | u64::from(self.fp) << 16,
            _ => {
                if self.top_busy {
                    return u64::from(self.top) | 1 << 63;
                }
                self.fill(32);
                let top = u64::from(self.peek32());
                if self.available() >= 32 {
                    top
                } else {
                    top | 1 << 63
                }
            }
        }
    }
    pub fn input_full(&self) -> bool {
        self.ifc == 8
    }
    pub fn output_empty(&self) -> bool {
        self.out_pos == self.out_end
    }
    /// Queues an input quadword, or refuses it while the FIFO is full.
    pub fn push(&mut self, v: u128) -> bool {
        if self.input_full() {
            return false;
        }
        self.fifo[usize::from((self.head + self.ifc) % 8)] = v;
        self.ifc += 1;
        self.process();
        true
    }
    pub fn pop(&mut self) -> Option<u128> {
        if self.output_empty() {
            return None;
        }
        let at = usize::from(self.out_pos);
        let q = u128::from_le_bytes(self.out[at..at + 16].try_into().unwrap());
        self.out_pos += 16;
        self.process();
        Some(q)
    }

    fn control(&mut self, v: u32) {
        self.ctrl = self.ctrl & !MODES | v & MODES;
        // DC precision 3 is reserved; the unit decodes it as 9 bits.
        if self.ctrl >> 16 & 3 == 3 {
            self.ctrl ^= 2 << 16;
        }
        if v & 1 << 30 != 0 {
            // A reset keeps the modes, matrices and CLUT, and interrupts.
            *self = Self {
                intra_matrix: self.intra_matrix,
                inter_matrix: self.inter_matrix,
                clut: self.clut,
                ctrl: self.ctrl & MODES,
                irq: true,
                ..Self::default()
            };
        }
    }
    fn issue(&mut self, v: u32) {
        self.command = v;
        self.ctrl &= !(ECD | SCD);
        self.busy = true;
        self.data_busy = false;
        self.top_busy = false;
        self.skip = 0;
        self.count = 0;
        self.gathered = 0;
        self.increment = 0;
        let skip = (v & 63) as u8;
        self.phase = match v >> 28 {
            // BCLR
            0 => {
                (self.head, self.ifc, self.fp) = (0, 0, 0);
                self.bp = (v & 127) as u8;
                IDLE
            }
            // IDEC and BDEC. A slice, or BDEC's DCR, restarts DC prediction.
            1 | 2 => {
                self.skip = skip;
                self.top_busy = true;
                self.quant = self.scale(v >> 16 & 31);
                if v >> 28 == 1 || v & 1 << 26 != 0 {
                    self.dc = [128 << self.precision(); 3];
                }
                HEADER
            }
            3 | 4 => {
                self.skip = skip;
                self.data_busy = true;
                self.top_busy = true;
                if v >> 28 == 3 { VDEC } else { FDEC }
            }
            5 => {
                self.skip = skip;
                MATRIX
            }
            6 => CLUT,
            7 | 8 if v & 0x7ff != 0 => GATHER,
            9 => {
                self.threshold = [(v & 511) as u16, (v >> 16 & 511) as u16];
                IDLE
            }
            7 | 8 => IDLE,
            op => {
                emu_common::probe::gap("IPU-command", op);
                IDLE
            }
        };
        if self.phase == IDLE {
            self.finish();
        } else {
            self.process();
        }
    }
    fn process(&mut self) {
        while self.busy {
            match self.step() {
                Flow::Next => {}
                Flow::Wait => return,
                Flow::Done => self.finish(),
            }
        }
    }
    fn finish(&mut self) {
        self.busy = false;
        self.data_busy = false;
        self.top_busy = false;
        self.phase = IDLE;
        self.irq = true;
    }
    fn step(&mut self) -> Flow {
        if self.skip > 0 {
            let n = u32::from(self.skip);
            self.fill(n);
            if self.available() < n {
                return Flow::Wait;
            }
            self.advance(n);
            self.skip = 0;
        }
        match self.phase {
            HEADER => self.header(),
            BLOCK => self.block(),
            COEFFICIENT => self.coefficient(),
            OUTPUT => self.output(),
            ADDRESS => self.address(),
            START => self.start_code(),
            SCAN => self.scan(),
            TOP => self.latch_top(),
            VDEC => self.vdec(),
            FDEC => self.fdec(),
            MATRIX => self.matrix(),
            CLUT => self.clut(),
            GATHER => self.gather(),
            CONVERT => self.convert(),
            DRAIN if self.pending() > 128 => Flow::Wait,
            _ => Flow::Done,
        }
    }

    fn fifo_pop(&mut self) -> Option<u128> {
        if self.ifc == 0 {
            return None;
        }
        let q = self.fifo[usize::from(self.head)];
        self.head = (self.head + 1) % 8;
        self.ifc -= 1;
        Some(q)
    }
    /// Moves quadwords into the window until it holds `bits` past `bp`.
    fn fill(&mut self, bits: u32) {
        while u32::from(self.fp) * 128 < u32::from(self.bp) + bits && self.fp < 2 {
            let Some(q) = self.fifo_pop() else { break };
            self.window[usize::from(self.fp)] = q.swap_bytes();
            self.fp += 1;
        }
    }
    fn available(&self) -> u32 {
        (u32::from(self.fp) * 128).saturating_sub(self.bp.into())
    }
    /// The next 32 window bits, zero past its end.
    fn peek32(&self) -> u32 {
        let first = if self.fp > 0 { self.window[0] } else { 0 };
        let second = if self.fp > 1 { self.window[1] } else { 0 };
        let bp = u32::from(self.bp);
        let bits = if bp == 0 {
            first
        } else {
            first << bp | second >> (128 - bp)
        };
        (bits >> 96) as u32
    }
    /// Consumes at most 63 bits the window holds.
    fn advance(&mut self, n: u32) {
        let bp = u32::from(self.bp) + n;
        if bp >= 128 {
            self.window[0] = self.window[1];
            self.fp -= 1;
            self.bp = (bp - 128) as u8;
        } else {
            self.bp = bp as u8;
        }
    }
    /// Decodes one symbol from the next 32 bits and consumes it, or waits
    /// until the window holds every bit the decode looked at.
    fn unit<T>(&mut self, decode: impl FnOnce(&mut Cursor) -> Option<T>) -> Unit<T> {
        self.fill(32);
        let mut c = Cursor::new(self.peek32());
        let value = decode(&mut c);
        let have = self.available().min(32);
        if c.need.max(c.used) > have {
            return if have < 32 { Unit::Wait } else { Unit::Bad };
        }
        match value {
            Some(v) => {
                self.advance(c.used);
                Unit::Ready(v)
            }
            None => Unit::Bad,
        }
    }
    fn pending(&self) -> usize {
        usize::from(self.out_end - self.out_pos)
    }
    fn stage(&mut self, bytes: usize) {
        self.out_pos = 0;
        self.out_end = bytes as u16;
    }
    fn precision(&self) -> u32 {
        self.ctrl >> 16 & 3
    }
    fn scale(&self, code: u32) -> u8 {
        if self.ctrl & QST != 0 {
            NONLINEAR[code as usize & 31]
        } else {
            (code as u8 & 31) << 1
        }
    }
    fn error(&mut self) -> Flow {
        self.ctrl |= ECD;
        Flow::Done
    }

    /// IDEC reads a macroblock type, the DCT type with DTD, and a new
    /// quantiser scale. BDEC takes them from the command, and reads the
    /// coded block pattern of a non-intra macroblock.
    fn header(&mut self) -> Flow {
        if self.command >> 28 == 1 {
            let dtd = self.command & 1 << 24 != 0;
            let decoded = self.unit(|c| {
                let modes = c.vlc(&vlc::I_TYPE)?.a;
                let field = dtd && c.take(1) != 0;
                let code = (modes & vlc::QUANT != 0).then(|| c.take(5));
                Some((field, code))
            });
            match decoded {
                Unit::Ready((field, code)) => {
                    self.modes = INTRA | if field { FIELD } else { 0 };
                    if let Some(code) = code {
                        self.quant = self.scale(code);
                    }
                }
                Unit::Wait => return Flow::Wait,
                Unit::Bad => return self.error(),
            }
        } else {
            let field = if self.command & 1 << 25 != 0 {
                FIELD
            } else {
                0
            };
            if self.command & 1 << 27 != 0 {
                self.modes = INTRA | field;
            } else {
                match self.unit(|c| Some(c.vlc(&vlc::BLOCK_PATTERN)?.a)) {
                    Unit::Ready(cbp) => {
                        self.modes = field;
                        self.cbp = cbp;
                    }
                    Unit::Wait => return Flow::Wait,
                    Unit::Bad => return self.error(),
                }
            }
        }
        if self.modes & INTRA != 0 {
            self.cbp = 0x3f;
        }
        self.block = 0;
        self.phase = BLOCK;
        Flow::Next
    }
    /// Starts the next block: its DC term when intra, nothing when uncoded.
    fn block(&mut self) -> Flow {
        let b = usize::from(self.block);
        if b == 6 {
            self.phase = OUTPUT;
            return Flow::Next;
        }
        self.coef = [0; 64];
        if self.cbp & 0x20 >> b == 0 {
            self.place(&[0; 64]);
            self.block += 1;
            return Flow::Next;
        }
        self.pos = 0;
        if self.modes & INTRA != 0 {
            let diff = match self.unit(|c| c.dc(b >= 4)) {
                Unit::Ready(diff) => diff,
                Unit::Wait => return Flow::Wait,
                Unit::Bad => return self.error(),
            };
            let cc = b.saturating_sub(3);
            self.dc[cc] = self.dc[cc].wrapping_add(diff as i16);
            let dc = i32::from(self.dc[cc]) << (3 - self.precision());
            self.coef[0] = dc.clamp(-2048, 2047) as i16;
            self.pos = 1;
        }
        self.phase = COEFFICIENT;
        Flow::Next
    }
    fn coefficient(&mut self) -> Flow {
        let intra = self.modes & INTRA != 0;
        let mpeg1 = self.ctrl & MP1 != 0;
        let table = if intra && self.ctrl & IVF != 0 {
            &vlc::TABLE_ONE
        } else {
            &vlc::TABLE_ZERO
        };
        let first = !intra && self.pos == 0;
        let (run, level) = match self.unit(|c| c.coefficient(table, first, mpeg1)) {
            Unit::Ready(Some(pair)) => pair,
            Unit::Ready(None) => {
                self.end_block(intra, mpeg1);
                return Flow::Next;
            }
            Unit::Wait => return Flow::Wait,
            Unit::Bad => return self.error(),
        };
        let pos = usize::from(self.pos) + usize::from(run);
        if pos > 63 {
            return self.error();
        }
        let i = if self.ctrl & ALTERNATE_SCAN != 0 {
            ALTERNATE[pos]
        } else {
            ZIGZAG[pos]
        };
        let weight = if intra {
            self.intra_matrix[i]
        } else {
            self.inter_matrix[i]
        };
        self.coef[i] = dequantise(
            level,
            i32::from(weight) * i32::from(self.quant),
            intra,
            mpeg1,
        );
        self.pos = pos as u8 + 1;
        Flow::Next
    }
    /// MPEG-2 toggles the last coefficient when the block sum is even.
    /// Intra pixels saturate to 0..255 and residuals to -256..255.
    fn end_block(&mut self, intra: bool, mpeg1: bool) {
        if !mpeg1 && self.coef.iter().map(|&c| i32::from(c)).sum::<i32>() & 1 == 0 {
            self.coef[63] ^= 1;
        }
        let (lo, hi) = if intra { (0, 255) } else { (-256, 255) };
        let block = idct(&self.coef).map(|p| p.clamp(lo, hi) as i16);
        self.place(&block);
        self.block += 1;
        self.phase = BLOCK;
    }
    /// Frame DCT stacks the luma blocks; field DCT interleaves their rows.
    fn place(&mut self, block: &[i16; 64]) {
        let b = usize::from(self.block);
        let field = self.modes & FIELD != 0;
        for (i, &v) in block.iter().enumerate() {
            let (y, x) = (i / 8, i % 8);
            let at = match b {
                0..4 if field => (b / 2 + 2 * y) * 16 + b % 2 * 8 + x,
                0..4 => (b / 2 * 8 + y) * 16 + b % 2 * 8 + x,
                _ => 256 + (b - 4) * 64 + i,
            };
            self.mb[at] = v;
        }
    }
    /// BDEC emits 384 halfwords; IDEC converts the macroblock to RGB.
    fn output(&mut self) -> Flow {
        if self.pending() != 0 {
            return Flow::Wait;
        }
        #[cfg(feature = "ps2-metrics")]
        {
            self.macroblocks += 1;
        }
        if self.command >> 28 == 2 {
            for (bytes, v) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(self.mb) {
                *bytes = v.to_le_bytes();
            }
            self.stage(768);
            self.phase = START;
        } else {
            let ycc = self.mb.map(|v| v as u8);
            let bytes = self.colour(&ycc, self.command & 1 << 25 != 0);
            self.stage(bytes);
            self.phase = ADDRESS;
        }
        Flow::Next
    }
    /// IDEC continues the slice while address increments follow. Escapes
    /// add 33, stuffing repeats, and anything else ends the slice. A skip
    /// restarts DC prediction.
    fn address(&mut self) -> Flow {
        match self.unit(|c| Some(c.vlc(&vlc::ADDRESS).map_or(0, |e| e.a))) {
            Unit::Wait => Flow::Wait,
            Unit::Ready(0) | Unit::Bad => {
                self.phase = START;
                Flow::Next
            }
            Unit::Ready(vlc::ESCAPE) => {
                self.increment = self.increment.saturating_add(33);
                Flow::Next
            }
            Unit::Ready(vlc::STUFFING) => Flow::Next,
            Unit::Ready(n) => {
                if self.increment.saturating_add(n.into()) > 1 {
                    self.dc = [128 << self.precision(); 3];
                }
                self.increment = 0;
                self.phase = HEADER;
                Flow::Next
            }
        }
    }
    /// A zero byte ahead means the data ended: skip to the next byte and
    /// past zero bytes, then expect a start code.
    fn start_code(&mut self) -> Flow {
        match self.unit(|c| Some(c.peek(8))) {
            Unit::Ready(0) => {
                self.advance((8 - u32::from(self.bp) % 8) % 8);
                self.phase = SCAN;
                Flow::Next
            }
            Unit::Ready(_) => {
                self.phase = TOP;
                Flow::Next
            }
            _ => Flow::Wait,
        }
    }
    fn scan(&mut self) -> Flow {
        match self.unit(|c| Some(c.peek(24))) {
            Unit::Ready(0) => {
                self.advance(8);
                Flow::Next
            }
            Unit::Ready(v) => {
                self.ctrl |= if v == 1 { SCD } else { ECD };
                self.phase = TOP;
                Flow::Next
            }
            _ => Flow::Wait,
        }
    }
    fn latch_top(&mut self) -> Flow {
        if self.pending() > 128 {
            return Flow::Wait;
        }
        match self.unit(|c| Some(c.peek(32))) {
            Unit::Ready(v) => {
                self.top = v;
                Flow::Done
            }
            _ => Flow::Wait,
        }
    }
    /// DATA holds the value in its low halfword and the code length above.
    /// An invalid code consumes nothing and reads as 0 with ECD.
    fn vdec(&mut self) -> Flow {
        let mpeg1 = self.ctrl & MP1 != 0;
        let types = match self.ctrl >> 24 & 7 {
            0 | 1 => Some(&vlc::I_TYPE),
            2 => Some(&vlc::P_TYPE),
            3 => Some(&vlc::B_TYPE),
            4 => Some(&vlc::D_TYPE),
            _ => None,
        };
        let table = self.command >> 26 & 3;
        let decoded = self.unit(|c| {
            let value = match table {
                0 => c
                    .lookup(&vlc::ADDRESS)
                    .filter(|e| mpeg1 || e.a != vlc::STUFFING)
                    .map(|e| {
                        c.skip(e.len.into());
                        i32::from(e.a)
                    }),
                1 => types.and_then(|t| c.vlc(t)).map(|e| i32::from(e.a)),
                2 => c.vlc(&vlc::MOTION).map(|e| {
                    let m = i32::from(e.a);
                    if m != 0 && c.take(1) != 0 { -m } else { m }
                }),
                _ => Some(match c.take(1) {
                    0 => 0,
                    _ if c.take(1) == 0 => 1,
                    _ => -1,
                }),
            };
            Some(value.map_or(0, |v| u32::from(v as u16) | c.used << 16))
        });
        match decoded {
            Unit::Ready(data) => {
                self.data = data;
                if data == 0 {
                    self.ctrl |= ECD;
                }
                self.phase = TOP;
                Flow::Next
            }
            _ => Flow::Wait,
        }
    }
    fn fdec(&mut self) -> Flow {
        match self.unit(|c| Some(c.peek(32))) {
            Unit::Ready(v) => {
                self.data = v;
                self.top = v;
                Flow::Done
            }
            _ => Flow::Wait,
        }
    }
    /// SETIQ reads 64 weights in zigzag order.
    fn matrix(&mut self) -> Flow {
        let Unit::Ready(v) = self.unit(|c| Some(c.take(8) as u8)) else {
            return Flow::Wait;
        };
        let i = ZIGZAG[usize::from(self.count)];
        if self.command & 1 << 27 != 0 {
            self.inter_matrix[i] = v;
        } else {
            self.intra_matrix[i] = v;
        }
        self.count += 1;
        if self.count == 64 {
            Flow::Done
        } else {
            Flow::Next
        }
    }
    /// SETVQ reads sixteen little-endian RGB16 entries.
    fn clut(&mut self) -> Flow {
        let Unit::Ready(v) = self.unit(|c| Some(c.take(8) as u16)) else {
            return Flow::Wait;
        };
        let k = usize::from(self.count / 2);
        self.clut[k] = if self.count.is_multiple_of(2) {
            v
        } else {
            self.clut[k] | v << 8
        };
        self.count += 1;
        if self.count == 32 {
            Flow::Done
        } else {
            Flow::Next
        }
    }
    /// CSC and PACK read whole macroblocks straight from the FIFO.
    fn gather(&mut self) -> Flow {
        let need = if self.command >> 28 == 7 { 384 } else { 1024 };
        while usize::from(self.gathered) < need {
            let Some(q) = self.fifo_pop() else {
                return Flow::Wait;
            };
            let at = usize::from(self.gathered);
            self.raw[at..at + 16].copy_from_slice(&q.to_le_bytes());
            self.gathered += 16;
        }
        self.phase = CONVERT;
        Flow::Next
    }
    fn convert(&mut self) -> Flow {
        if self.pending() != 0 {
            return Flow::Wait;
        }
        let bytes = if self.command >> 28 == 7 {
            let mut ycc = [0; 384];
            ycc.copy_from_slice(&self.raw[..384]);
            self.colour(&ycc, false)
        } else {
            self.pack()
        };
        self.stage(bytes);
        self.gathered = 0;
        self.count += 1;
        self.phase = if u32::from(self.count) < self.command & 0x7ff {
            GATHER
        } else {
            DRAIN
        };
        Flow::Next
    }
    /// YCbCr to RGBA32, or RGBA16 with OFM. TH0 clears dark pixels, TH1
    /// makes them translucent, and SGN offsets the colour channels.
    fn colour(&mut self, ycc: &[u8; 384], sign: bool) -> usize {
        let rgb16 = self.command & 1 << 27 != 0;
        let dither = self.command & 1 << 26 != 0;
        let [th0, th1] = self.threshold;
        // Both rows of the 4:2:0 block share eight chroma pairs.
        for row in 0..8 {
            let offsets: [_; 8] = std::array::from_fn(|col| {
                let c = 8 * row + col;
                chroma(ycc[256 + c], ycc[320 + c])
            });
            for i in row * 32..row * 32 + 32 {
                let (y, x) = (i / 16, i % 16);
                let mut px = rgb(ycc[i], offsets[x / 2]);
                let below = |t: u16| px[..3].iter().all(|&v| u16::from(v) < t);
                let (clear, translucent) = (th0 > 0 && below(th0), below(th1));
                if clear {
                    px = [0; 4];
                } else if translucent {
                    px[3] = 0x40;
                }
                if sign {
                    for v in &mut px[..3] {
                        *v ^= 0x80;
                    }
                }
                if rgb16 {
                    let v = to_rgb16(px, x, y, dither);
                    self.out[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
                } else {
                    self.out[4 * i..4 * i + 4].copy_from_slice(&px);
                }
            }
        }
        if rgb16 { 512 } else { 1024 }
    }
    /// RGBA32 to RGBA16, or with OFM clear to 4-bit indices of the nearest
    /// CLUT colours, the even pixel in the low nibble.
    fn pack(&mut self) -> usize {
        let dither = self.command & 1 << 26 != 0;
        let mut pixels = [0u16; 256];
        for (i, p) in pixels.iter_mut().enumerate() {
            let px = self.raw[4 * i..4 * i + 4].try_into().unwrap();
            *p = to_rgb16(px, i % 16, i / 16, dither);
        }
        if self.command & 1 << 27 != 0 {
            for (bytes, p) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(pixels) {
                *bytes = p.to_le_bytes();
            }
            return 512;
        }
        for i in 0..128 {
            self.out[i] = self.nearest(pixels[2 * i + 1]) << 4 | self.nearest(pixels[2 * i]);
        }
        128
    }
    /// Squared distance over the 5-bit channels. Ties go to the lower index.
    fn nearest(&self, colour: u16) -> u8 {
        let channels = |c: u16| [c & 31, c >> 5 & 31, c >> 10 & 31].map(i32::from);
        let p = channels(colour);
        let mut best = (i32::MAX, 0);
        for (k, &entry) in self.clut.iter().enumerate() {
            let q = channels(entry);
            let d = (0..3).map(|j| (p[j] - q[j]).pow(2)).sum::<i32>();
            if d < best.0 {
                best = (d, k as u8);
            }
        }
        best.1
    }
}

/// Intra weights scale by q/16, non-intra ones by (2|level| + 1) q/32.
/// MPEG-1 makes each nonzero result odd. All saturate to 12 bits.
fn dequantise(level: i32, weight: i32, intra: bool, mpeg1: bool) -> i16 {
    if level == 0 {
        return 0;
    }
    let magnitude = level.abs();
    let mut v = if intra {
        (magnitude * weight) >> 4
    } else {
        ((2 * magnitude + 1) * weight) >> 5
    };
    if mpeg1 && v != 0 && v & 1 == 0 {
        v -= 1;
    }
    (if level < 0 { -v } else { v }).clamp(-2048, 2047) as i16
}

/// Separable integer IDCT. The row pass keeps six fraction bits.
fn idct(coef: &[i16; 64]) -> [i32; 64] {
    if coef[1..].iter().all(|&c| c == 0) {
        let row = (i32::from(coef[0]) * COSINE[0][0] + 64) >> 7;
        let dc = (i64::from(row) * i64::from(COSINE[0][0]) + (1 << 18)) >> 19;
        return [dc as i32; 64];
    }
    // Mirrored columns have equal even terms and opposite odd terms.
    // Keep the two rounding points. Horizontal sums fit i32 even at
    // i16 extremes, while vertical products need the wider accumulator.
    let mut rows = [[0i32; 8]; 8];
    for (row, f) in rows.iter_mut().zip(coef.as_chunks::<8>().0) {
        if *f == [0; 8] {
            continue;
        }
        let f = f.map(i32::from);
        for x in 0..4 {
            let even = f[0] * COSINE[0][x]
                + f[2] * COSINE[2][x]
                + f[4] * COSINE[4][x]
                + f[6] * COSINE[6][x]
                + 64;
            let odd = f[1] * COSINE[1][x]
                + f[3] * COSINE[3][x]
                + f[5] * COSINE[5][x]
                + f[7] * COSINE[7][x];
            row[x] = (even + odd) >> 7;
            row[7 - x] = (even - odd) >> 7;
        }
    }
    let mut out = [0; 64];
    for y in 0..4 {
        for x in 0..8 {
            let term = |i: usize| i64::from(rows[i][x]) * i64::from(COSINE[i][y]);
            let even = term(0) + term(2) + term(4) + term(6) + (1 << 18);
            let odd = term(1) + term(3) + term(5) + term(7);
            out[8 * y + x] = ((even + odd) >> 19) as i32;
            out[8 * (7 - y) + x] = ((even - odd) >> 19) as i32;
        }
    }
    out
}

#[test]
fn butterfly_matches_matrix_on_sparse_dense_and_extreme_blocks() {
    let mut seed = 0x3247615au32;
    for k in 0..1024 {
        let f = std::array::from_fn(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            match k {
                0 => i16::MIN,
                1 => i16::MAX,
                2..=65 if i != k - 2 => 0,
                _ if k % 4 == 0 && i != 0 => 0,
                _ => (seed >> 16) as i16,
            }
        });
        assert_eq!(idct(&f), matrix_idct(&f));
    }
}

#[cfg(test)]
fn matrix_idct(coef: &[i16; 64]) -> [i32; 64] {
    let mut rows = [[0i32; 8]; 8];
    let mut used = 0u8;
    for (v, row) in rows.iter_mut().enumerate() {
        let f = &coef[v * 8..v * 8 + 8];
        if f.iter().all(|&c| c == 0) {
            continue;
        }
        used |= 1 << v;
        for (x, r) in row.iter_mut().enumerate() {
            let s: i32 = (0..8).map(|u| i32::from(f[u]) * COSINE[u][x]).sum();
            *r = (s + 64) >> 7;
        }
    }
    let mut out = [0; 64];
    for (i, p) in out.iter_mut().enumerate() {
        let (y, x) = (i / 8, i % 8);
        let s: i64 = (0..8)
            .filter(|v| used >> v & 1 != 0)
            .map(|v| i64::from(rows[v][x]) * i64::from(COSINE[v][y]))
            .sum();
        *p = ((s + (1 << 18)) >> 19) as i32;
    }
    out
}

/// ITU-R BT.601 studio range to full range, with 7-bit fraction weights.
fn chroma(cb: u8, cr: u8) -> [i32; 3] {
    let (cb, cr) = (i32::from(cb) - 128, i32::from(cr) - 128);
    [
        (0xcc * cr) >> 6,
        ((-0x68 * cr) >> 6) + ((-0x32 * cb) >> 6),
        (0x102 * cb) >> 6,
    ]
}
fn rgb(y: u8, offsets: [i32; 3]) -> [u8; 4] {
    let lum = (0x95 * (i32::from(y) - 16).max(0)) >> 6;
    let [r, g, b] = offsets.map(|c| ((lum + c + 1) >> 1).clamp(0, 255) as u8);
    [r, g, b, 0x80]
}

/// The alpha bit marks translucent pixels.
fn to_rgb16(px: [u8; 4], x: usize, y: usize, dither: bool) -> u16 {
    let d = if dither { DITHER[y & 3][x & 3] } else { 0 };
    let c = |v: u8| ((i32::from(v) + d).clamp(0, 255) >> 3) as u16;
    c(px[0]) | c(px[1]) << 5 | c(px[2]) << 10 | u16::from(px[3] == 0x40) << 15
}
