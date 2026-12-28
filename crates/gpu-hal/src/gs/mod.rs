//! Portable Graphics Synthesizer. GIF writes, transfers, texturing,
//! framebuffer operations and CRTC all address a single swizzled 4 MiB RAM.
mod batch;
mod draw;
mod feedback;
mod footprint;
mod lod;
mod packet;
pub use batch::{Batch, GS_BUFFER_SIZE, GS_DRAW_LANES};
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
pub(crate) use batch::{REGIONS, Submission, copy_dirty_pages};
mod scanout;
mod swizzle;
#[cfg(test)]
mod tests;
mod worker;
use emu_common::{PageRam, state_fields};
pub use packet::{Quad, Tag};
pub use swizzle::Surface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GsResidency {
    OnContextDestroy,
    BeforeFrontend,
}

pub trait GsBackend: Send {
    fn residency(&self) -> GsResidency;
    fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut Batch,
        need_pages: [u64; 8],
    ) -> bool;
}

impl<T: GsBackend + ?Sized> GsBackend for std::sync::Arc<std::sync::Mutex<T>> {
    fn residency(&self) -> GsResidency {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .residency()
    }
    fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut Batch,
        need_pages: [u64; 8],
    ) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve_gs(vram, dirty, gpu_unmirrored, batch, need_pages)
    }
}

#[derive(Default, Clone, Copy)]
struct Vertex {
    x: i32,
    y: i32,
    z: u32,
    rgba: u32,
    uv: [u16; 2],
    stq: [u32; 3],
    fog: u8,
}
state_fields!(Vertex,x,y,z,rgba,uv,stq,fog; |v| (-65535..=65535).contains(&v.x)&&(-65535..=65535).contains(&v.y));

/// Upload tracking is host state. Restoring any snapshot invalidates the
/// GPU copy without changing a byte in the serialized representation.
struct Dirty([u64; 8]);
impl Dirty {
    #[inline(always)]
    fn mark(&mut self, word: usize) {
        let page = word >> 11;
        self.0[page / 64] |= 1 << (page % 64);
    }
}
impl emu_common::state::State for Dirty {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        if s.reading() {
            self.0.fill(u64::MAX)
        }
        Ok(())
    }
}

#[cfg(feature = "ps2-metrics")]
/// Work since the last completed presentation. Queued records can still
/// require CPU replay. Worker time overlaps the emulation thread.
#[derive(Default, Debug)]
pub struct Activity {
    pub draws: u64,
    pub queued: u64,
    /// Draws kept on the CPU, indexed by the `batch` reject reasons:
    /// CPU only, AA1, target format, non-finite STQ, target wrap,
    /// depth alias, feedback.
    pub rejected: [u64; batch::REJECT_REASONS],
    pub replayed: u64,
    /// Headless software scanout forces the remaining draws to replay.
    pub scanout_replay: u64,
    /// Scissored samples before Z/alpha tests, counting overdraw.
    pub covered: u64,
    pub submitted_samples: u64,
    /// Bytes that the host wrote for the device.
    pub staged_bytes: u64,
    pub upload_words: u64,
    /// IMAGE words whose addresses the device computes.
    pub gpu_upload_words: u64,
    /// Transfers that write an address twice, which keeps them on the CPU.
    pub aliased_uploads: u64,
    pub gpu_resolves: u64,
    pub readback_syncs: u64,
    pub worker_ns: u64,
    pub tail_ns: u64,
    pub queue_ns: u64,
    pub drain_ns: u64,
}

/// GS input captured from a known state, replayed offline to compare the
/// CPU rasterizer with a GPU backend record by record (`ps2-debug`).
#[cfg(any(feature = "ps2-debug", test))]
#[derive(Default)]
pub struct Recording {
    /// The serialized `Reference` when the capture started.
    pub state: Vec<u8>,
    /// Register writes (`0..=127`), then the [`op`] codes, in guest order.
    pub ops: Vec<(u16, u64)>,
}

/// Non-register entries of a [`Recording`].
#[cfg(any(feature = "ps2-debug", test))]
pub mod op {
    pub const IMAGE: u16 = 128;
    pub const DOWNLOAD: u16 = 0x100;
    pub const RESET: u16 = 0x101;
    pub const CHECKPOINT: u16 = 0x102;
    /// A completed field. The value is the bob flag.
    pub const SCANOUT: u16 = 0x103;
    pub const CSR: u16 = 0x104;
    pub const FEEDBACK: u16 = 0x105;
    /// `DISPLAY + i` sets privileged display register image `i`.
    pub const DISPLAY: u16 = 0x110;
}

#[cfg(any(feature = "ps2-debug", test))]
impl Recording {
    const OPS: &'static str = "gs_ops.bin";
    const STATE: &'static str = "gs_state.bin";

    /// Write `gs_state.bin` and `gs_ops.bin` (little-endian op and value
    /// pairs, 16 bytes each) into `dir`.
    pub fn write_to(&self, dir: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(format!("{dir}/{}", Self::STATE), &self.state)?;
        let mut ops = Vec::with_capacity(16 * self.ops.len());
        for &(op, value) in &self.ops {
            ops.extend_from_slice(&u64::from(op).to_le_bytes());
            ops.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(format!("{dir}/{}", Self::OPS), ops)
    }

    pub fn read_from(dir: &str) -> std::io::Result<Self> {
        let state = std::fs::read(format!("{dir}/{}", Self::STATE))?;
        let bytes = std::fs::read(format!("{dir}/{}", Self::OPS))?;
        let (pairs, rest) = bytes.as_chunks::<16>();
        if !rest.is_empty() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let ops = pairs
            .iter()
            .map(|p| {
                let (op, value) = p.split_at(8);
                (
                    u64::from_le_bytes(op.try_into().unwrap()) as u16,
                    u64::from_le_bytes(value.try_into().unwrap()),
                )
            })
            .collect();
        Ok(Self { state, ops })
    }
}

struct Raster {
    #[cfg(feature = "ps2-metrics")]
    activity: Activity,
    #[cfg(feature = "ps2-debug")]
    watch: Option<(i32, i32)>,
    #[cfg(any(feature = "ps2-debug", test))]
    recording: Option<Box<Recording>>,
    packet: packet::Packet,
    batch: batch::Batch,
    backend: Option<Box<dyn GsBackend>>,
    gpu_unmirrored: [u64; 8],
    dirty: Dirty,
    vram: PageRam<{ 4 << 20 }>,
    regs: [u64; 128],
    vertices: [Vertex; 3],
    count: usize,
    cursor: usize,
    pack: u128,
    held: usize,
}
/// Privileged registers stay on the emulation thread. The rasterizer
/// and its single VRAM allocation move together at command boundaries.
pub struct Reference {
    #[cfg(feature = "ps2-metrics")]
    wait_ns: [u64; 2],
    raster: Option<Box<Raster>>,
    worker: Option<Box<worker::Worker>>,
    pub display: [u64; 16],
    pub csr: u64,
    pub imr: u64,
    pub busdir: u64,
    pub siglbl: u64,
}

impl emu_common::state::State for Reference {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.finish();
        let r = self.raster.as_mut().unwrap();
        if s.reading() {
            r.batch.clear();
            r.gpu_unmirrored = [0; 8];
        } else {
            r.checkpoint();
        }
        r.dirty.state(s)?;
        r.vram.state(s)?;
        r.regs.state(s)?;
        self.display.state(s)?;
        self.csr.state(s)?;
        self.imr.state(s)?;
        self.busdir.state(s)?;
        self.siglbl.state(s)?;
        r.vertices.state(s)?;
        r.count.state(s)?;
        r.cursor.state(s)?;
        r.pack.state(s)?;
        r.held.state(s)?;
        if r.count >= 3 || r.held >= 64 || r.cursor > 4096 * 4096 {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}

impl Reference {
    #[cfg(feature = "ps2-metrics")]
    pub fn take_activity(&mut self) -> Activity {
        let r = self.settled();
        let mut result = std::mem::take(&mut r.activity);
        result.staged_bytes = r.batch.staged_bytes.take();
        [result.queue_ns, result.drain_ns] = std::mem::take(&mut self.wait_ns);
        result
    }
    pub fn new() -> Option<Self> {
        let mut gs = Self {
            #[cfg(feature = "ps2-metrics")]
            wait_ns: [0; 2],
            raster: Some(Box::new(Raster {
                #[cfg(feature = "ps2-metrics")]
                activity: Default::default(),
                #[cfg(feature = "ps2-debug")]
                watch: std::env::var("OBELISK_PS2_PIXEL").ok().and_then(|s| {
                    let (x, y) = s.split_once(',')?;
                    Some((x.parse().ok()?, y.parse().ok()?))
                }),
                #[cfg(any(feature = "ps2-debug", test))]
                recording: None,
                packet: Default::default(),
                batch: Default::default(),
                backend: None,
                gpu_unmirrored: [0; 8],
                dirty: Dirty([u64::MAX; 8]),
                vram: PageRam::new()?,
                regs: [0; 128],
                vertices: [Vertex::default(); 3],
                count: 0,
                cursor: 0,
                pack: 0,
                held: 0,
            })),
            worker: None,
            display: [0; 16],
            csr: 0,
            imr: 0,
            busdir: 0,
            siglbl: 0,
        };
        gs.reset();
        Some(gs)
    }
    /// Reset the GS, but not the GIF.
    pub fn reset(&mut self) {
        let r = self.settled();
        #[cfg(any(feature = "ps2-debug", test))]
        r.record(op::RESET, 0);
        r.batch.clear();
        r.gpu_unmirrored = [0; 8];
        r.dirty.0.fill(u64::MAX);
        r.vram.as_mut_slice().fill(0);
        r.regs.fill(0);
        r.regs[0x1a] = 1;
        r.regs[0x46] = 1;
        r.regs[0x40..=0x41].fill(0x07ff000007ff0000);
        r.regs[0x4c..=0x4d].fill(10 << 16);
        r.regs[0x4e..=0x4f].fill(1 << 32);
        r.count = 0;
        r.vertices.fill(Vertex::default());
        r.cursor = 0;
        r.pack = 0;
        r.held = 0;
        self.display.fill(0);
        self.csr = 0x551b4000;
        self.imr = 0x7f00;
        self.busdir = 0;
        self.siglbl = 0;
    }
    /// Local memory after pending work, for `ps2-debug` dumps.
    #[cfg(any(feature = "ps2-debug", test))]
    pub fn debug_vram(&mut self) -> &[u8] {
        self.sync();
        self.raster.as_ref().unwrap().vram.as_slice()
    }
    pub fn read(&mut self, s: Surface, x: usize, y: usize) -> u32 {
        self.sync();
        self.raster.as_ref().unwrap().raw_read(s, x, y)
    }
    pub fn write(&mut self, s: Surface, x: usize, y: usize, v: u32) {
        self.sync();
        self.raster.as_mut().unwrap().raw_write(s, x, y, v)
    }
    pub fn enable_compute(&mut self) {
        self.settled().enable_compute();
    }
    /// Draw on a device from now on. The worker sends it batches while the
    /// caller goes on, so finish the GS before you lock the device.
    pub fn attach_backend(&mut self, backend: Box<dyn GsBackend>) {
        let r = self.settled();
        r.enable_compute();
        // A new device has nothing that the CPU lacks.
        r.gpu_unmirrored = [0; 8];
        r.backend = Some(backend);
    }
    pub fn has_backend(&mut self) -> bool {
        self.finished().backend.is_some()
    }
    pub fn frontend_boundary(&mut self) -> bool {
        let r = self.settled();
        #[cfg(any(feature = "ps2-debug", test))]
        r.record(op::CHECKPOINT, 0);
        if r.backend
            .as_ref()
            .is_some_and(|b| b.residency() == GsResidency::BeforeFrontend)
        {
            r.checkpoint();
            return r.backend.is_some();
        }
        true
    }
    pub fn checkpoint_vram(&mut self) -> bool {
        let r = self.settled();
        #[cfg(any(feature = "ps2-debug", test))]
        r.record(op::CHECKPOINT, 0);
        let had_backend = r.backend.is_some();
        r.checkpoint();
        !had_backend || r.backend.is_some()
    }
    pub fn checkpoint(&mut self) {
        #[cfg(any(feature = "ps2-debug", test))]
        self.settled().record(op::CHECKPOINT, 0);
        self.sync();
    }
    /// Bring the CPU copy up to date without recording a guest boundary.
    fn sync(&mut self) {
        self.settled().checkpoint();
    }
    pub fn download(&mut self) -> u64 {
        let r = self.settled();
        #[cfg(any(feature = "ps2-debug", test))]
        r.record(op::DOWNLOAD, 0);
        r.download()
    }
    /// Take whole quadwords of GIF packets. The caller reports those that
    /// the EE can observe to [`Self::signal`].
    #[inline]
    pub fn packet(&mut self, quads: &[Quad]) {
        if self.worker.is_some() {
            self.submit(quads);
        } else {
            self.raster.as_mut().unwrap().unpack(quads);
        }
    }
    /// The GIF loses the rest of its packet.
    pub fn drop_packet(&mut self) {
        self.restart_packet(Default::default());
    }
    /// Save or restore how far the current packet has been unpacked. Return
    /// its tag, and how many registers or quadwords of it are left.
    pub fn packet_state(
        &mut self,
        s: &mut emu_common::state::Stream<'_>,
    ) -> Result<(Tag, u32), emu_common::state::InvalidState> {
        let packet = &mut self.settled().packet;
        emu_common::state::State::state(packet, s)?;
        Ok((packet.tag, packet.left))
    }
    /// Write to a register outside any packet, for tests and replays.
    pub fn reg(&mut self, id: usize, v: u64) {
        self.signal(id & 127, v);
        self.settled().command(id & 127, v);
    }
    /// Pass on an IMAGE word outside any packet, for tests and replays.
    pub fn upload(&mut self, v: u64) {
        self.settled().image(&[v.to_le_bytes()]);
    }
    /// SIGNAL, FINISH and LABEL reach the EE at once, ahead of the drawing.
    pub fn signal(&mut self, id: usize, v: u64) {
        match id {
            0x60 | 0x62 => {
                let shift = if id == 0x60 {
                    self.csr |= 1;
                    0
                } else {
                    32
                };
                let mask = (v >> 32) << shift;
                self.siglbl = (self.siglbl & !mask) | ((v << shift) & mask)
            }
            0x61 => self.csr |= 2,
            _ => (),
        }
    }
}

#[cfg(any(feature = "ps2-debug", test))]
impl Reference {
    /// Capture GS input from the current state until [`Self::take_recording`].
    pub fn start_recording(&mut self) {
        let mut state = vec![0; (4 << 20) + 65536];
        let capacity = state.len();
        let mut stream = emu_common::state::Stream::Write(&mut state);
        emu_common::state::State::state(self, &mut stream).expect("GS state exceeds capture");
        let used = capacity - stream.remaining();
        state.truncate(used);
        self.settled().recording = Some(Box::new(Recording {
            state,
            ops: Vec::new(),
        }));
    }

    pub fn take_recording(&mut self) -> Option<Recording> {
        self.settled().recording.take().map(|r| *r)
    }

    /// Apply one recorded entry. A scanout only marks a field boundary.
    pub fn replay(&mut self, op: u16, value: u64) {
        match op {
            0..=127 => self.reg(op as usize, value),
            op::IMAGE => self.upload(value),
            op::DOWNLOAD => {
                self.download();
            }
            op::RESET => self.reset(),
            op::CHECKPOINT => self.checkpoint(),
            op::CSR => self.csr = value,
            op::FEEDBACK => {
                self.feedback_line(value as u16);
            }
            op::DISPLAY..0x120 => self.display[usize::from(op - op::DISPLAY)] = value,
            _ => (),
        }
    }
}
impl Raster {
    #[cfg(any(feature = "ps2-debug", test))]
    #[inline(always)]
    fn record(&mut self, op: u16, value: u64) {
        if let Some(r) = &mut self.recording {
            r.ops.push((op, value));
        }
    }
    #[inline(always)]
    fn raw_read(&self, s: Surface, x: usize, y: usize) -> u32 {
        self.read_at(s.address(x, y))
    }
    #[inline(always)]
    fn read_at(&self, (word, shift, mask): (usize, usize, u32)) -> u32 {
        let v = &self.vram.as_slice()[word * 4..][..4];
        (u32::from_le_bytes(v.try_into().unwrap()) >> shift) & mask
    }
    #[inline(always)]
    fn raw_write(&mut self, s: Surface, x: usize, y: usize, v: u32) {
        self.write_at(s.address(x, y), v)
    }
    #[inline(always)]
    fn write_at(&mut self, (word, shift, mask): (usize, usize, u32), v: u32) {
        self.dirty.mark(word);
        let p = &mut self.vram.as_mut_slice()[word * 4..][..4];
        // A full-word surface always starts at bit zero. For partial
        // writes, preserve neighboring bits as they are now, including
        // any preceding depth write to the same word.
        if mask == u32::MAX {
            p.copy_from_slice(&v.to_le_bytes());
            return;
        }
        let old = u32::from_le_bytes((&*p).try_into().unwrap());
        p.copy_from_slice(&((old & !(mask << shift)) | ((v & mask) << shift)).to_le_bytes())
    }
    fn coord(&self, dst: bool) -> Option<(usize, usize)> {
        let size = self.regs[0x52];
        let w = size as usize & 4095;
        let h = (size >> 32) as usize & 4095;
        if self.cursor >= w * h {
            return None;
        }
        let pos = self.regs[0x51];
        let (mut x, mut y) = (self.cursor % w, self.cursor / w);
        if self.regs[0x53] & 3 == 2 {
            if pos & (1 << 59) != 0 {
                y = h - 1 - y
            }
            if pos & (1 << 60) != 0 {
                x = w - 1 - x
            }
        }
        let offset = pos >> (if dst { 32 } else { 0 });
        Some((
            (offset as usize + x) & 2047,
            ((offset >> 16) as usize + y) & 2047,
        ))
    }
    pub fn upload(&mut self, v: u64) {
        if self.regs[0x53] & 3 != 0 {
            return;
        }
        if self.pixels_left() == 0 {
            self.held = 0;
            self.pack = 0;
            return;
        }
        self.prepare_transfer(false);
        if self.batch.gpu_transfer {
            self.upload_gpu(&[v.to_le_bytes()]);
            return;
        }
        let dst = Surface::transfer(self.regs[0x50] >> 32);
        // A complete IMAGE word in one row can share its coordinate
        // calculation, page lookup and dirty bit across the whole group.
        if self.held == 0 && self.pack == 0 && self.upload_group(dst, v) {
            return;
        }
        self.upload_partial(dst, v);
    }

    /// Pixels of the rectangle that the transfer has not reached.
    fn pixels_left(&self) -> usize {
        let size = self.regs[0x52];
        let total = (size as usize & 4095) * ((size >> 32) as usize & 4095);
        total.saturating_sub(self.cursor)
    }

    /// As `upload` for each word. Nothing can come between them, so the first
    /// one decides which side handles them all.
    fn upload_words(&mut self, mut words: &[[u8; 8]]) {
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.upload_words += words.len() as u64;
        }
        while let Some((&first, rest)) = words.split_first() {
            self.upload(u64::from_le_bytes(first));
            words = if self.batch.gpu_transfer {
                self.upload_gpu(rest)
            } else {
                rest
            };
        }
    }

    #[inline]
    fn upload_group(&mut self, dst: Surface, v: u64) -> bool {
        let count = match dst.format {
            0 | 0x30 => 2,
            2 | 10 | 0x32 | 0x3a => 4,
            19 => 8,
            20 => 16,
            _ => return false,
        };
        let width = self.regs[0x52] as usize & 4095;
        let start_x = (self.regs[0x51] >> 32) as usize;
        // Aligned rows and an aligned cursor keep all pixels in
        // one 256-byte block, even when X wraps at 2048.
        if (self.cursor | width | start_x) & (count - 1) != 0 {
            return false;
        }
        let Some((x, y)) = self.coord(true) else {
            return true;
        };
        let (word, shift, _) = dst.address(x, y);
        self.cursor += count;
        self.dirty.mark(word);
        let ram = self.vram.as_mut_slice();
        if count == 2 {
            // Even X places the two 32-bit pixels in adjacent words.
            ram[word * 4..][..8].copy_from_slice(&v.to_le_bytes());
            return true;
        }
        // Merge the same lanes of two consecutive VRAM words.
        // A group of four pixels consists of two pairs four words apart.
        let mut merge = |at: usize, bits: u64, mask: u64| {
            let bytes = &mut ram[at * 4..][..8];
            let old = u64::from_le_bytes((&*bytes).try_into().unwrap());
            let value = (old & !(mask << shift)) | ((bits & mask) << shift);
            bytes.copy_from_slice(&value.to_le_bytes());
        };
        if count == 4 {
            for i in 0..2 {
                let pair = v >> (32 * i);
                merge(
                    word + i * 4,
                    (pair & 0xffff) | (pair << 16),
                    0x0000_ffff_0000_ffff,
                );
            }
        } else {
            for i in 0..4 {
                // The second set of four indices toggles bit 3 even
                // when the swizzled row has permuted the two groups.
                let at = (word ^ ((i & 2) * 4)) + (i & 1) * 4;
                if count == 8 {
                    let pair = v >> (16 * i);
                    merge(at, (pair & 0xff) | (pair << 24), 0x0000_00ff_0000_00ff);
                } else {
                    // PSMT4 pixels eight columns apart are in the same
                    // word, eight bits apart in corresponding bytes.
                    let four = v >> (8 * i);
                    let packed = (four & 0xff) | ((four >> 24) & 0xff00);
                    merge(at, packed | (packed << 28), 0x0000_0f0f_0000_0f0f);
                }
            }
        }
        true
    }

    fn upload_partial(&mut self, dst: Surface, v: u64) {
        self.pack |= (v as u128) << self.held;
        self.held += 64;
        while self.held >= dst.bits() {
            let Some((x, y)) = self.coord(true) else {
                self.held = 0;
                self.pack = 0;
                break;
            };
            self.raw_write(dst, x, y, self.pack as u32);
            self.pack >>= dst.bits();
            self.held -= dst.bits();
            self.cursor += 1;
        }
    }
    pub fn download(&mut self) -> u64 {
        if self.regs[0x53] & 3 != 1 {
            return 0;
        }
        if !self.batch.transfer_checked {
            let src = self.transfer_footprint(false);
            self.sync_for_cpu(src, footprint::Pages::EMPTY);
            self.batch.transfer_checked = true;
        }
        let src = Surface::transfer(self.regs[0x50]);
        while self.held < 64 {
            let Some((x, y)) = self.coord(false) else {
                break;
            };
            self.pack |= (self.raw_read(src, x, y) as u128) << self.held;
            self.held += src.bits();
            self.cursor += 1;
        }
        let result = self.pack as u64;
        self.pack >>= 64;
        self.held = self.held.saturating_sub(64);
        result
    }
    fn prim(&self) -> u64 {
        if self.regs[0x1a] & 1 != 0 {
            self.regs[0]
        } else {
            self.regs[0] & 7 | self.regs[0x1b] & !7
        }
    }
    /// TEX1.LCM selects a fixed signed 7.4 bias K. For a fixed LOD
    /// the filter can be resolved once, including for GPU submissions.
    /// Use the same selection when bounding the possible texture taps.
    fn linear_filter(&self, ctx: usize) -> bool {
        let tex1 = self.regs[0x14 + ctx];
        let mag = tex1 & 32 != 0;
        if tex1 & 1 == 0 || tex1 & (1 << 43) != 0 {
            return mag;
        }
        match tex1 >> 6 & 7 {
            0 | 2 | 3 => false,
            1 | 4 | 5 => true,
            _ => mag,
        }
    }
    pub fn reg(&mut self, id: usize, v: u64) {
        let id = id & 127;
        // Decode once on the GS worker, including A+D and REGLIST.
        #[cfg(feature = "reference")]
        match id {
            0x14 | 0x15 => {
                let mmin = (v >> 6 & 7) as u32;
                if mmin > 5 {
                    emu_common::probe::gap("GS-TEX1-MMIN", mmin);
                }
                if v & 0x1c == 0x1c {
                    emu_common::probe::gap("GS-TEX1-MXL", (v >> 2 & 7) as u32);
                }
            }
            0..=10
            | 12..=15
            | 0x16..=0x1c
            | 0x22
            | 0x34..=0x37
            | 0x3b
            | 0x3d
            | 0x3f..=0x54
            | 0x60..=0x62
            | 0x7f => (),
            _ => emu_common::probe::gap("GS-register", id as u32),
        }
        // ps2-debug: texture and transfer setup. Without the feature the
        // condition is a constant false.
        #[cfg(feature = "ps2-debug")]
        if matches!(id, 6 | 7 | 0x53) && {
            static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *TRACE.get_or_init(|| std::env::var_os("OBELISK_GS_TRACE").is_some())
        } {
            if id == 6 || id == 7 {
                eprintln!(
                    "GS TEX0 ctx{} tbp={:#x} tbw={} psm={:#x} tw={} th={} tcc={} tfx={} cbp={:#x} cpsm={:#x} csm={} csa={} cld={}",
                    id - 6,
                    v & 16383,
                    (v >> 14) & 63,
                    (v >> 20) & 63,
                    (v >> 26) & 15,
                    (v >> 30) & 15,
                    (v >> 34) & 1,
                    (v >> 35) & 3,
                    (v >> 37) & 16383,
                    (v >> 51) & 15,
                    (v >> 55) & 1,
                    (v >> 56) & 31,
                    (v >> 61) & 7
                );
            }
            if id == 0x53 {
                let b = self.regs[0x50];
                eprintln!(
                    "GS TRX dir={} sbp={:#x} sbw={} spsm={:#x} dbp={:#x} dbw={} dpsm={:#x} pos={:#x} size={}x{}",
                    v & 3,
                    b & 16383,
                    (b >> 16) & 63,
                    (b >> 24) & 63,
                    (b >> 32) & 16383,
                    (b >> 48) & 63,
                    (b >> 56) & 63,
                    self.regs[0x51],
                    self.regs[0x52] & 4095,
                    (self.regs[0x52] >> 32) & 4095
                );
            }
        }
        self.regs[id] = v;
        if (0x50..=0x53).contains(&id) {
            self.batch.transfer_checked = false;
            self.batch.gpu_transfer = false;
        }
        match id {
            0 => self.count = 0,
            6 | 7 => self.auto_levels(id & 1, v),
            4 | 5 | 12 | 13 => {
                let offset = self.regs[0x18 + ((self.prim() >> 9) as usize & 1)];
                let uv = self.regs[3];
                let st = self.regs[2];
                let color = self.regs[1];
                let fog = id & 1 == 0;
                let vert = Vertex {
                    x: (v as u16 as i32) - (offset as u16 as i32),
                    y: ((v >> 16) as u16 as i32) - ((offset >> 32) as u16 as i32),
                    z: (v >> 32) as u32 & if fog { 0xffffff } else { u32::MAX },
                    fog: ((if fog { v } else { self.regs[10] }) >> 56) as u8,
                    rgba: color as u32,
                    uv: [uv as u16 & 16383, (uv >> 16) as u16 & 16383],
                    stq: [st as u32, (st >> 32) as u32, (color >> 32) as u32],
                };
                self.vertex(vert, id < 8)
            }
            0x16 | 0x17 => {
                // TEX2 updates just the pixel format and palette fields of TEX0.
                let tex = &mut self.regs[6 + (id & 1)];
                let mask = (63 << 20) | (u64::MAX << 37);
                *tex = (*tex & !mask) | (v & mask);
            }
            0x53 => {
                self.cursor = 0;
                self.held = 0;
                self.pack = 0;
                if v & 3 == 2 {
                    self.prepare_transfer(true);
                    let src = Surface::transfer(self.regs[0x50]);
                    let dst = Surface::transfer(self.regs[0x50] >> 32);
                    while let Some((x, y)) = self.coord(false) {
                        let (u, w) = self.coord(true).unwrap();
                        self.raw_write(dst, u, w, self.raw_read(src, x, y));
                        self.cursor += 1;
                    }
                }
            }
            0x54 => self.upload(v),
            _ => (),
        }
    }
}
impl Reference {
    pub fn size(&self) -> (usize, usize) {
        let index = if self.display[0] & 1 != 0 { 8 } else { 10 };
        let d = self.display[index];
        if d == 0 {
            return (640, 448);
        }
        let w = (((d >> 32) & 4095) + 1) / (((d >> 23) & 15) + 1);
        let h = (((d >> 44) & 2047) + 1) / (((d >> 27) & 3) + 1);
        (w.clamp(1, 1280) as usize, h.clamp(1, 1024) as usize)
    }
    pub fn scanout(&mut self, out: &mut [u32], bob: bool) {
        #[cfg(any(feature = "ps2-debug", test))]
        {
            let (display, csr) = (self.display, self.csr);
            let r = self.settled();
            for (i, v) in (0..).zip(display) {
                r.record(op::DISPLAY + i, v);
            }
            r.record(op::CSR, csr);
            r.record(op::SCANOUT, u64::from(bob));
        }
        #[cfg(feature = "ps2-metrics")]
        {
            let gs = self.settled();
            gs.activity.scanout_replay += gs.batch.pending();
            gs.activity.submitted_samples += gs.batch.samples;
        }
        self.sync();
        let r = self.raster.as_ref().unwrap();
        let (w, h) = self.size();
        let (fb1, fb2) = (self.display[7], self.display[9]);
        let pm = scanout::sources(self.display[0] as u32, fb1, fb2);
        let bg = self.display[14] as u32;
        let field = self.display[2] & 3 == 3;
        let bob = self.display[2] & 1 != 0 && bob;
        let repeat = field || bob;
        let stride = if repeat { 2 * w } else { w };
        let xrgb = |c: u32| 0xff000000 | (c & 255) << 16 | c & 0xff00 | (c >> 16) & 255;
        let fixed = pm & 32 != 0;
        let mix = (pm >> 8) & 255;
        let second = pm & 2 != 0;
        let single = match pm {
            0 => {
                out[..w * h].fill(xrgb(bg));
                return;
            }
            1 => Some(fb1),
            2 => Some(fb2),
            _ => None,
        };
        let packed = w.is_multiple_of(16) && pm & 128 == 0 && scanout::paired(pm, fb1, fb2);
        for (line, rows) in out[..w * h].chunks_mut(stride).enumerate() {
            let (row, duplicate) = rows.split_at_mut(w);
            let y = if bob && !field {
                2 * line + ((self.csr >> 13) as usize & 1)
            } else {
                line
            };
            if packed {
                r.scanout16(row, y, pm, fb1, fb2);
            } else if let Some(d) = single {
                let fb = Surface::display(d);
                let ox = (d >> 32) as usize & 2047;
                let sy = y + ((d >> 43) as usize & 2047);
                let mut draw = |format| {
                    let s = Surface { format, ..fb };
                    for (x, pixel) in row.iter_mut().enumerate() {
                        *pixel = xrgb(expand(r.raw_read(s, ox + x, sy), s));
                    }
                };
                // PSMCT24 and PSMCT32 share addresses. The host alpha
                // byte is opaque in both cases.
                match fb.format {
                    0 | 1 => draw(0),
                    2 => draw(2),
                    format => draw(format),
                }
            } else {
                let fetch = |id: usize, x: usize| {
                    let d = self.display[id];
                    let fb = Surface::display(d);
                    let sx = x + ((d >> 32) as usize & 2047);
                    let sy = y + ((d >> 43) as usize & 2047);
                    expand(r.raw_read(fb, sx, sy), fb)
                };
                for (x, pixel) in row.iter_mut().enumerate() {
                    let c1 = fetch(7, x);
                    let alpha = if fixed { mix } else { c1 >> 24 };
                    let b = if second { fetch(9, x) } else { bg };
                    *pixel = xrgb(channels(|l| {
                        (channel(c1, l) * alpha + channel(b, l) * (255 - alpha)) / 255
                    }));
                }
            }
            // An odd display height ends with one unpaired row.
            if !duplicate.is_empty() {
                duplicate.copy_from_slice(row);
            }
        }
    }
}
/// Stage a host-only display plan, followed by the original DISPFB1,
/// DISPFB2 and BGCOLOR as they were when the field was staged.
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference")
))]
pub(crate) fn scanout_constants(mut display: [u32; 4], crtc: [u64; 3], gs: bool) -> [u32; 12] {
    if gs {
        // Keep these flags in sync with ps2_gs_scanout.comp.
        const FILTERS: u32 = 8 | 16 | 32;
        const PACKED16: u32 = 64;
        let [first, second, _] = crtc;
        display[1] = scanout::sources(display[1], first, second);
        display[3] &= !PACKED16;
        if display[3] & FILTERS == 0 && scanout::paired(display[1], first, second) {
            display[3] |= PACKED16;
        }
    }
    let mut words = [0; 12];
    words[..4].copy_from_slice(&display);
    for (pair, v) in words[4..].as_chunks_mut::<2>().0.iter_mut().zip(crtc) {
        *pair = [v as u32, (v >> 32) as u32];
    }
    words
}
fn expand(c: u32, s: Surface) -> u32 {
    if s.bits() != 16 {
        return c;
    }
    (c & 31) << 3 | (c & 992) << 6 | (c & 31744) << 9 | (c & 32768) << 16
}
fn channel(c: u32, l: u32) -> u32 {
    (c >> (l * 8)) & 255
}
fn channels(f: impl Fn(u32) -> u32) -> u32 {
    (0..4).fold(0, |c, l| c | ((f(l) & 255) << (l * 8)))
}

#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
impl Reference {
    /// The buffer of a new device before its first pass, and the constants of
    /// each pass. Used by the headless comparison probe, which replays the
    /// same pending commands on the CPU.
    #[cfg(any(feature = "ps2-debug", test))]
    pub fn debug_submission(&mut self) -> (Vec<u8>, Vec<[u32; 4]>) {
        let mut buffer = vec![0; GS_BUFFER_SIZE];
        let mut submission = Submission::default();
        submission.stage(self, true, |offset, bytes| {
            buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
        });
        submission.copy_pages(&mut buffer);
        (buffer, submission.work().1.to_vec())
    }

    #[cfg_attr(
        not(any(
            feature = "vulkan",
            target_os = "ios",
            all(target_os = "macos", feature = "reference")
        )),
        allow(dead_code)
    )]
    pub(crate) fn vram_and_state_mut(
        &mut self,
    ) -> (
        &mut [u8],
        &mut [u64; 8],
        &mut [u64; 8],
        &mut Batch,
        [u64; 3],
    ) {
        let crtc = [self.display[7], self.display[9], self.display[14]];
        let r = self.finished();
        (
            r.vram.as_mut_slice(),
            &mut r.dirty.0,
            &mut r.gpu_unmirrored,
            &mut r.batch,
            crtc,
        )
    }
}
