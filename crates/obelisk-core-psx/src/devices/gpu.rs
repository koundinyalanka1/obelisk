use cpu_r3000a::BusFault;
use gpu_hal::raster::{self, Batch, Rasterizer, Span};

use crate::devices::raster::{Beam, Video};
#[cfg(test)]
use crate::devices::raster::{PIXELS, WIDTH};

mod copy;
mod cost;
mod fifo;
mod line;
#[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
mod lookahead;
#[cfg(feature = "geometry-timing")]
#[path = "gpu/geometry.rs"]
mod lookahead;
#[cfg(feature = "gpu-timing")]
pub(crate) use lookahead::WAIT_COUNTERS;
mod polygon;
mod rectangle;
use copy::CopyPacket;
use fifo::{Fifo, Framer};
use line::LinePacket;
use polygon::{Drawing, Style, Vertex};
use rectangle::RectanglePacket;

#[cfg(test)]
mod tests;

const VRAM_WIDTH: usize = 1024;
const VRAM_HEIGHT: usize = 512;
const X_MASK: usize = VRAM_WIDTH - 1;
const Y_MASK: usize = VRAM_HEIGHT - 1;
const FILL_UNIT: usize = 16;
const TPAGE_MASK: u32 = 0x1ff;

const NONINTERLACED_FIELD: u32 = 1 << 13;
const DISPLAY_DISABLED: u32 = 1 << 23;
const IRQ_REQUEST: u32 = 1 << 24;
const DMA_REQUEST: u32 = 1 << 25;
const COMMAND_READY: u32 = 1 << 26;
const READ_READY: u32 = 1 << 27;
const WRITE_READY: u32 = 1 << 28;

/// Upload pixels reach VRAM 16 at a time, or at the end of a row. The
/// SCPH-5501 left a 16x1 upload's row untouched when GP1(00h) cut it after
/// four words (07SRS). The grouping of wider rows is not captured; this
/// model counts 16 pixels from the start of each row.
#[derive(Clone, Copy, Default)]
struct UploadBuffer {
    row: usize,
    x: usize,
    len: usize,
    pixels: [u16; 16],
}

#[derive(Clone, Copy, Default)]
struct ImageCursor {
    origin_x: u16,
    y: u16,
    column: u16,
    width: u16,
    rows_left: u16,
}

/// Transfer and copy sizes keep only the bits below the axis length, and
/// zero selects the whole axis: `((size - 1) & mask) + 1`.
fn extent(value: u32, mask: usize) -> usize {
    ((value as usize).wrapping_sub(1) & mask) + 1
}

impl ImageCursor {
    fn new(origin: u32, size: u32) -> Self {
        Self {
            origin_x: origin as u16 & X_MASK as u16,
            y: (origin >> 16) as u16 & Y_MASK as u16,
            column: 0,
            width: extent(size & 0xffff, X_MASK) as u16,
            rows_left: extent(size >> 16, Y_MASK) as u16,
        }
    }

    fn next_pixel(&mut self) -> usize {
        let x = usize::from(self.origin_x + self.column) & X_MASK;
        let index = usize::from(self.y) * VRAM_WIDTH + x;
        self.column += 1;
        if self.column == self.width {
            self.column = 0;
            self.y = (self.y + 1) & Y_MASK as u16;
            self.rows_left -= 1;
        }
        index
    }

    fn next_pair(&mut self) -> (usize, Option<usize>) {
        let low = self.next_pixel();
        (low, (self.rows_left != 0).then(|| self.next_pixel()))
    }
}

#[derive(Clone, Copy, Default)]
enum Rectangle {
    Fill(u16),
    #[default]
    Upload,
    Readback,
}

#[derive(Clone, Copy)]
enum PolygonWord {
    Color,
    Position,
    Uv(u32),
}

enum PolygonStep {
    Pending,
    Page(u32),
    Triangle([Vertex; 3]),
}

#[derive(Clone, Copy)]
struct PolygonOp(u8);

impl PolygonOp {
    fn gouraud(self) -> bool {
        self.0 & 0x10 != 0
    }

    fn textured(self) -> bool {
        self.0 & 4 != 0
    }

    fn vertex_count(self) -> u8 {
        3 + ((self.0 >> 3) & 1)
    }
}

#[derive(Clone, Copy)]
struct PolygonPacket {
    previous: [Vertex; 2],
    next: PolygonWord,
    color: u32,
    clut: u16,
    received: u8,
    op: PolygonOp,
}

impl PolygonPacket {
    fn new(command: u32) -> Self {
        Self {
            previous: [Vertex::default(); 2],
            next: PolygonWord::Position,
            color: command & 0x00ff_ffff,
            clut: 0,
            received: 0,
            op: PolygonOp((command >> 24) as u8),
        }
    }

    fn push(&mut self, word: u32) -> PolygonStep {
        let vertex = match self.next {
            PolygonWord::Color => {
                self.color = word & 0x00ff_ffff;
                self.next = PolygonWord::Position;
                return PolygonStep::Pending;
            }
            PolygonWord::Position if self.op.textured() => {
                self.next = PolygonWord::Uv(word);
                return PolygonStep::Pending;
            }
            PolygonWord::Position => Vertex::new(word, self.color),
            PolygonWord::Uv(xy) => {
                if self.received == 0 {
                    self.clut = (word >> 16) as u16;
                }
                Vertex::new(xy, self.color).with_uv(word)
            }
        };
        let [a, b] = self.previous;
        self.previous = [b, vertex];
        self.received += 1;
        self.next = if self.op.gouraud() {
            PolygonWord::Color
        } else {
            PolygonWord::Position
        };
        if self.received >= 3 {
            PolygonStep::Triangle([a, b, vertex])
        } else if self.op.textured() && self.received == 2 {
            PolygonStep::Page((word >> 16) & TPAGE_MASK)
        } else {
            PolygonStep::Pending
        }
    }
}

#[derive(Clone, Copy, Default)]
enum Packet {
    #[default]
    Command,
    Polygon(PolygonPacket),
    Line(LinePacket),
    Rectangle(RectanglePacket),
    Copy(CopyPacket),
    Origin(Rectangle),
    Size {
        rectangle: Rectangle,
        origin: u32,
    },
    Upload(ImageCursor),
    Readback(ImageCursor),
}

#[derive(Clone, Copy, Default)]
enum ReadLatch {
    #[default]
    PowerOn,
    /// 07SRS measured zero in bits 31..20 after GP1(00h). The low bits of
    /// a direct GPUREAD after reset have not been characterized.
    AfterReset,
    Word(u32),
}

#[derive(Clone, Copy, Default)]
struct Registers {
    packet: Packet,
    drawing: Drawing,
    draw_mode: u32,
    texture_window: u32,
    dma_direction: u32,
    mask_bits: u32,
    display_enabled: bool,
    display_x: usize,
    display_y: usize,
    /// GP1(06h)-(08h); the raster applies them at each field start.
    video: Video,
    read_latch: ReadLatch,
    /// GPUSTAT bit 24, set by GP0(1Fh); `irq_edge` records each rising edge.
    irq: bool,
    irq_edge: bool,
}

struct Submission {
    #[cfg(feature = "gpu-timing")]
    preview: Option<lookahead::Preview>,
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    recording: Option<raster::OrderedDraws>,
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    stop_recording: bool,
    #[cfg(feature = "geometry-timing")]
    cache_seed: bool,
    #[cfg(feature = "geometry-timing")]
    pending_clear: u8,
    triangle_setup_ns: Option<u64>,
    ordered_prepare_ns: u64,
    visibility: raster::VramVisibility,
    dirty: raster::VramTiles,
    renderer: Option<Box<dyn Rasterizer>>,
    batch: Box<Batch>,
    queued: Option<Box<Batch>>,
    texture_timing: Option<Box<raster::TextureTiming>>,
    pending: Option<raster::DrawList>,
    in_flight: Option<(raster::VramTiles, core::ops::Range<usize>)>,
    failed: bool,
}

impl Submission {
    fn new() -> Self {
        #[cfg(any(test, feature = "reference"))]
        let renderer = Some(Box::<gpu_hal::raster::Reference>::default() as Box<dyn Rasterizer>);
        #[cfg(not(any(test, feature = "reference")))]
        let renderer = None;
        Self {
            #[cfg(feature = "geometry-timing")]
            cache_seed: true,
            #[cfg(feature = "geometry-timing")]
            pending_clear: 0,
            visibility: raster::VramVisibility::Immediate,
            dirty: raster::VramTiles::default(),
            renderer,
            #[cfg(feature = "gpu-timing")]
            preview: None,
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            recording: None,
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            stop_recording: false,
            triangle_setup_ns: None,
            ordered_prepare_ns: 0,
            batch: Batch::new(),
            queued: None,
            texture_timing: None,
            pending: None,
            in_flight: None,
            failed: false,
        }
    }

    fn drain(&mut self, vram: &mut [u16]) {
        if self
            .pending
            .as_ref()
            .is_none_or(|list| list.batch.count == 0)
        {
            return;
        }
        self.resolve(vram);
        let list = self.pending.as_mut().unwrap();
        list.batch.take_upload_from(&mut self.batch);
        list.batch.group_draw_rows();
        if let Some(written) = self
            .renderer
            .as_mut()
            .and_then(|r| r.enqueue(vram, &mut list.batch))
        {
            self.in_flight = Some((list.take_written_tiles(), written));
        } else {
            self.failed = true;
        }
        list.reset();
    }

    fn resident(&self) -> bool {
        cfg!(feature = "resident-vram") && self.visibility != raster::VramVisibility::Immediate
    }

    fn read_dirty(&mut self, vram: &mut [u16], tiles: raster::VramTiles) {
        if !tiles.is_empty() {
            self.failed |= !self
                .renderer
                .as_mut()
                .is_some_and(|r| r.read_tiles(vram, &tiles, &self.batch));
        }
    }

    fn publish(&mut self, vram: &mut [u16]) {
        #[cfg(feature = "geometry-timing")]
        {
            if self.preview.is_some() && !self.cache_seed {
                self.failed |= !self
                    .renderer
                    .as_mut()
                    .unwrap()
                    .snapshot_cache(&mut self.batch);
            }
            match self.pending_clear {
                1 => self.batch.clear_texels(),
                2 => self.batch.clear_cache(),
                _ => {}
            }
        }
        if self.resident() {
            let tiles = core::mem::take(&mut self.dirty);
            self.read_dirty(vram, tiles);
        }
    }

    fn resolve(&mut self, vram: &mut [u16]) {
        if let Some((tiles, written)) = self.in_flight.take() {
            if self.resident() {
                self.dirty.merge(&tiles);
            }
            self.failed |= !self
                .renderer
                .as_mut()
                .is_some_and(|r| r.resolve(vram, written));
        }
    }

    fn prepare_sources(&mut self, vram: &mut [u16]) {
        if self
            .pending
            .as_mut()
            .is_some_and(|list| list.writes_source_of(&self.batch))
        {
            self.drain(vram);
        }
        let earlier_source = self.resident() && self.dirty.overlaps_source(&self.batch);
        if earlier_source
            || self
                .in_flight
                .as_mut()
                .is_some_and(|(tiles, _)| tiles.overlaps_source(&self.batch))
        {
            self.resolve(vram);
            if self.resident() {
                let tiles = self.dirty.take_sources(&self.batch);
                self.read_dirty(vram, tiles);
            }
        }
    }

    fn flush(&mut self, vram: &mut [u16]) {
        #[cfg(feature = "gpu-timing")]
        self.finish_preview(vram);
        self.finish_group(vram);
        self.drain(vram);
        self.resolve(vram);
    }

    fn finish_group(&mut self, vram: &mut [u16]) {
        let Some(queued) = self.queued.as_mut().filter(|b| b.count != 0) else {
            return;
        };
        let textured = queued.flags & raster::TEXTURED != 0;
        let parallel = (!textured && self.pending.is_some())
            || self
                .texture_timing
                .as_ref()
                .is_some_and(|timing| !textured || timing.finish_parallel(queued));
        if parallel {
            if !self.pending.as_mut().unwrap().can_append(queued) {
                self.drain(vram);
            }
            let queued = self.queued.as_mut().unwrap();
            self.pending.as_mut().unwrap().append(queued);
            if textured {
                self.batch.copy_cache_from(queued);
            }
            queued.count = 0;
            // Start the first sizable list while the CPU builds the next one.
            // With one submission in flight, the second list can use the full buffer.
            let list = self.pending.as_ref().unwrap();
            if self.in_flight.is_none() && list.batch.count as usize >= list.batch.rows.len() / 4 {
                self.drain(vram);
            }
            return;
        }
        self.drain(vram);
        self.resolve(vram);
        let resident = self.resident();
        let queued = self.queued.as_mut().unwrap();
        if resident {
            self.dirty.mark(queued);
        }
        queued.take_upload_from(&mut self.batch);
        self.failed |= !self
            .renderer
            .as_mut()
            .is_some_and(|r| r.execute(vram, queued));
        if textured {
            self.batch.copy_cache_from(queued);
        }
        queued.count = 0;
    }

    fn invalidate(&mut self, vram: &mut [u16], all: bool) {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        {
            if let Some(record) = &mut self.recording {
                self.stop_recording |= !record.append_clear(all);
                return;
            }
            if let Some(preview) = &mut self.preview
                && preview.draws.consume_clear(all)
            {
                if preview.draws.consumed == preview.draws.len() {
                    self.finish_preview(vram);
                }
                return;
            }
        }
        #[cfg(feature = "geometry-timing")]
        if self.preview.is_some() {
            self.pending_clear = self.pending_clear.max(if all { 2 } else { 1 });
            return;
        }
        self.finish_textures(vram);
        if all {
            self.batch.clear_cache();
        } else {
            self.batch.clear_texels();
        }
    }

    fn finish_textures(&mut self, vram: &mut [u16]) {
        #[cfg(feature = "gpu-timing")]
        {
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            {
                self.stop_recording |= self.recording.is_some();
            }
            self.finish_preview(vram);
        }
        if self
            .queued
            .as_ref()
            .is_some_and(|q| q.flags & raster::TEXTURED != 0)
        {
            self.finish_group(vram);
        }
    }

    #[cfg(feature = "geometry-timing")]
    fn enqueue_transfer(&mut self, vram: &mut [u16]) {
        self.batch.seed_cache = core::mem::take(&mut self.cache_seed);
        self.dirty.mark(&self.batch);
        if let Some(range) = self
            .renderer
            .as_mut()
            .unwrap()
            .enqueue(vram, &mut self.batch)
        {
            self.in_flight = Some((raster::VramTiles::default(), range));
        } else {
            self.failed = true;
        }
        self.batch.seed_cache = false;
    }

    fn submit(&mut self, vram: &mut [u16]) {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        {
            if let Some(record) = &mut self.recording {
                self.stop_recording |= !record.append(&self.batch);
                return;
            }
            if let Some(preview) = &mut self.preview {
                preview.can_retry = true;
            }
            if self.consume_preview(vram) || self.start_texture(vram) {
                return;
            }
            if self.preview.is_some()
                && self.batch.kind == raster::DRAW
                && self.batch.count == 0
                && (self.batch.flags & raster::TEXTURED == 0 || !self.batch.needs_palette())
            {
                return;
            }
        }
        #[cfg(feature = "geometry-timing")]
        if self.preview.is_some() {
            if self.batch.kind == raster::DRAW {
                self.issue_draw(vram);
            } else {
                self.finish_preview(vram);
                self.enqueue_transfer(vram);
            }
            return;
        }
        let count = self.batch.count as usize;
        let textured = self.batch.flags & raster::TEXTURED != 0;
        if count == 0 && self.batch.kind == raster::DRAW && self.texture_timing.is_some() {
            // A clipped indexed draw can load its CLUT, but never fetches texels
            // or writes VRAM. Account for that guest access without a GPU fence.
            if textured && self.batch.mode & (1 << 8) == 0 {
                self.finish_textures(vram);
                if self.batch.needs_palette() {
                    self.prepare_sources(vram);
                    let timing = self.texture_timing.as_mut().unwrap();
                    timing.begin(&self.batch);
                    timing.measure(vram, &mut self.batch);
                    timing.finish_parallel(&mut self.batch);
                }
            }
            return;
        }
        if self.batch.kind == raster::DRAW
            && let Some(queued) = self.queued.as_ref()
            && (!textured
                || (count != 0
                    && self.texture_timing.is_some()
                    && !self.batch.writes_texture_source()))
        {
            if count == 0 {
                return;
            }
            let (mode, flags, clut, window) = if textured {
                (
                    self.batch.mode,
                    self.batch.flags,
                    self.batch.clut,
                    self.batch.window,
                )
            } else {
                // Untextured colors and gradients are captured in each span.
                (
                    self.batch.mode & (3 << 5),
                    self.batch.flags & (raster::SEMI | raster::DITHER),
                    0,
                    0,
                )
            };
            let mask = self.batch.mask;
            if queued.count != 0
                && (queued.mode != mode
                    || queued.mask != mask
                    || queued.flags != flags
                    || queued.clut != clut
                    || queued.window != window
                    || queued.count as usize + count > queued.rows.len())
            {
                self.finish_group(vram);
            }
            if textured && self.queued.as_ref().unwrap().count == 0 {
                self.prepare_sources(vram);
            }
            let queued = self.queued.as_mut().unwrap();
            if queued.count == 0 {
                queued.begin(raster::DRAW, mode, mask);
                queued.flags = flags;
                queued.clut = clut;
                queued.window = window;
                if textured {
                    queued.copy_cache_from(&self.batch);
                    self.texture_timing.as_mut().unwrap().begin(&self.batch);
                }
            }
            if textured {
                self.texture_timing
                    .as_mut()
                    .unwrap()
                    .measure(vram, &mut self.batch);
            }
            let start = queued.count as usize;
            queued.rows[start..start + count].copy_from_slice(&self.batch.rows[..count]);
            queued.count += self.batch.count;
            return;
        }
        self.flush(vram);
        if self.resident() {
            self.dirty.mark(&self.batch);
        }
        self.failed |= !self
            .renderer
            .as_mut()
            .is_some_and(|r| r.execute(vram, &mut self.batch));
    }
}

pub(crate) struct Gpu {
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    preview_decoder: Option<Box<Gpu>>,
    render: Submission,
    vram: Vec<u16>,
    regs: Registers,
    upload: UploadBuffer,
    fifo: Fifo,
    framer: Framer,
    /// System ticks before the GPU takes another word from the FIFO.
    busy: u32,
    /// Drawing time of the command being decoded.
    meter: cost::Meter,
    /// Pixels drawn by all commands so far: the coverage tests read it.
    #[cfg(test)]
    drawn: u32,
    /// Raster state, not a register: in a 480-line interlaced field, whether
    /// the displayed rows have odd parity relative to the display origin.
    field: Option<bool>,
    /// GP1(09h) bit 0. It survived GP1(00h) on the SCPH-5501 (07SRS).
    second_megabyte: bool,
}

/// Words the SCPH-5501 took from the FIFO even while it was drawing, so they
/// never filled it (gpu-fifo, gputime 13GFF): the no-operation opcodes and
/// the drawing area and offset. Every other word waits behind the drawing.
fn skips_queue(word: u32) -> bool {
    matches!(word >> 24, 0x00 | 0x04..=0x1e | 0xe0 | 0xe3..=0xe5 | 0xe7..=0xef)
}

impl Gpu {
    pub(crate) fn new() -> Option<Self> {
        let mut vram = Vec::new();
        vram.try_reserve_exact(VRAM_WIDTH * VRAM_HEIGHT).ok()?;
        vram.resize(VRAM_WIDTH * VRAM_HEIGHT, 0);
        Some(Self {
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            preview_decoder: None,
            render: Submission::new(),
            vram,
            regs: Registers::default(),
            upload: UploadBuffer::default(),
            fifo: Fifo::default(),
            framer: Framer::Command,
            busy: 0,
            meter: cost::Meter::default(),
            #[cfg(test)]
            drawn: 0,
            field: None,
            second_megabyte: false,
        })
    }

    pub(crate) fn set_renderer(&mut self, renderer: Box<dyn Rasterizer>) {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        self.observe_clock(lookahead::Boundary::Hazard);
        self.render.flush(&mut self.vram);
        self.render.publish(&mut self.vram);
        self.render.visibility = renderer.vram_visibility();
        let hardware = renderer.uses_batch_cache();
        #[cfg(not(feature = "gpu-timing"))]
        let native_timing = false;
        #[cfg(feature = "gpu-timing")]
        let native_timing = renderer.supports_texture_timing();
        self.render.texture_timing = (hardware && !native_timing).then(Box::default);
        #[cfg(feature = "gpu-timing")]
        {
            self.render.preview = native_timing.then(lookahead::Preview::new);
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            {
                self.preview_decoder =
                    native_timing.then(Self::new).flatten().map(|mut decoder| {
                        decoder.render.recording = Some(raster::OrderedDraws::default());
                        Box::new(decoder)
                    });
            }
        }
        // The exact-receipt renderer still uses the ordinary queue for
        // untextured draws after an invalidated DMA prediction.
        let ordered = cfg!(feature = "geometry-timing") && native_timing;
        self.render.pending = (hardware && !ordered).then(raster::DrawList::default);
        self.render.renderer = Some(renderer);
        self.render.queued = (!ordered).then(Batch::new);
        if self.render.resident()
            && let Some(queued) = &mut self.render.queued
        {
            // Only the machine batch owns CPU uploads. A new scratch batch's
            // initial full upload would overwrite newer native pixels.
            queued.clear_upload();
            if let Some(list) = &mut self.render.pending {
                list.batch.clear_upload();
            }
        }
        self.render.batch.upload_all();
    }

    pub(crate) fn take_ordered_prepare_ns(&mut self) -> u64 {
        core::mem::take(&mut self.render.ordered_prepare_ns)
    }

    pub(crate) fn triangle_setup_timer(&mut self) -> &mut Option<u64> {
        &mut self.render.triangle_setup_ns
    }

    pub(crate) fn finish_draws(&mut self) -> Result<(), BusFault> {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        self.observe_clock(lookahead::Boundary::Hazard);
        self.render.flush(&mut self.vram);
        if self.render.failed {
            Err(BusFault::Unsupported)
        } else {
            Ok(())
        }
    }

    pub(crate) fn publish_vram(&mut self) {
        self.render.publish(&mut self.vram);
    }

    pub(crate) fn checkpoint_vram(&mut self) -> Result<(), BusFault> {
        self.finish_draws()?;
        self.publish_vram();
        if self.render.failed {
            Err(BusFault::Unsupported)
        } else {
            Ok(())
        }
    }

    pub(crate) fn frontend_boundary(&mut self) -> Result<(), BusFault> {
        #[cfg(feature = "geometry-timing")]
        if self.render.visibility == raster::VramVisibility::OnContextDestroy {
            // Submit in guest order. Scanout reads the same buffer on the same
            // queue. CPU observations and controlled teardown still finish it.
            self.render.finish_preview(&mut self.vram);
            self.render.finish_group(&mut self.vram);
            self.render.drain(&mut self.vram);
            return if self.render.failed {
                Err(BusFault::Unsupported)
            } else {
                Ok(())
            };
        }
        if self.render.visibility == raster::VramVisibility::BeforeFrontend {
            self.checkpoint_vram()
        } else {
            self.finish_draws()
        }
    }

    pub(crate) fn reset(&mut self, video: Video) {
        #[cfg(feature = "gpu-timing")]
        self.render.finish_preview(&mut self.vram);
        self.render.resolve(&mut self.vram);
        #[cfg(feature = "geometry-timing")]
        {
            self.render.cache_seed = true;
            self.render.pending_clear = 0;
        }
        self.render.dirty = raster::VramTiles::default();
        self.render.failed = false;
        if let Some(list) = &mut self.render.pending {
            list.reset();
        }
        if let Some(queued) = self.render.queued.as_mut() {
            queued.count = 0;
        }
        self.render.batch.upload_all();
        self.vram.fill(0);
        self.field = None;
        self.second_megabyte = false;
        self.regs = Registers::default();
        self.regs.video = video;
        self.render.batch.clear_cache();
        self.command_reset();
    }

    /// GP1(00h) and GP1(01h) discard the queued words, the drawing in
    /// progress and any upload pixels not yet written. A VRAM readback keeps
    /// running: GPUSTAT bit 27 stayed set and GPUREAD went on returning the
    /// rectangle after either reset (07SRS, gputime 15GRS).
    fn command_reset(&mut self) {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        self.forget_clock();
        self.fifo.clear();
        self.busy = 0;
        self.upload.len = 0;
        if self.read_ready() {
            self.framer = Framer::Readback;
        } else {
            self.regs.packet = Packet::Command;
            self.framer = Framer::Command;
        }
    }

    fn set_draw_mode(&mut self, mode: u32) {
        let old = self.regs.draw_mode;
        let four_bit = |mode: u32| mode & (3 << 7) == 0;
        if (old ^ mode) & 0x1f != 0 || four_bit(old) != four_bit(mode) {
            self.render.invalidate(&mut self.vram, false);
        }
        self.regs.draw_mode = mode;
    }

    fn read_ready(&self) -> bool {
        matches!(self.regs.packet, Packet::Readback(_))
    }

    /// Whether DMA2 may start a block or list node. In direction 2 it waits
    /// for an empty FIFO: on the SCPH-5501 a list of 64x64 rectangles or
    /// triangles finished transferring only as the GPU began the last but
    /// one (gputime 11GDM). Direction 1 asks only for room.
    pub(crate) fn dma_ready(&self, from_ram: bool) -> bool {
        match (from_ram, self.regs.dma_direction) {
            (true, 1) => !self.fifo.is_full(),
            (true, 2) => self.fifo.is_empty(),
            (false, 3) => self.read_ready(),
            _ => false,
        }
    }

    /// Whether DMA2 may move the next word of a block or node it has begun.
    /// Direction 1 pauses on a full FIFO. Other directions move the whole
    /// block, and a word that overflows the FIFO is refused.
    pub(crate) fn dma_word_ready(&self, from_ram: bool) -> bool {
        !(from_ram && self.regs.dma_direction == 1 && self.fifo.is_full())
    }

    pub(crate) fn status(&self) -> u32 {
        let mut status = NONINTERLACED_FIELD
            | (self.regs.draw_mode & 0x7ff)
            | (self.regs.mask_bits << 11)
            | (self.regs.dma_direction << 29)
            | (u32::from(self.regs.video.mode & 0x3f) << 17)
            | (u32::from(self.regs.video.mode >> 6) << 16);
        let empty = self.fifo.is_empty();
        if self.read_ready() {
            status |= READ_READY;
        }
        if empty {
            status |= WRITE_READY;
        }
        if empty && self.busy == 0 && matches!(self.regs.packet, Packet::Command) {
            status |= COMMAND_READY;
        }
        if self.dma_ready(true) || self.dma_ready(false) {
            status |= DMA_REQUEST;
        }
        if !self.regs.display_enabled {
            status |= DISPLAY_DISABLED;
        }
        if self.regs.irq {
            status |= IRQ_REQUEST;
        }
        status
    }

    /// Returns whether GP0(1Fh) raised IRQ1 since the last call.
    pub(crate) fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.regs.irq_edge)
    }

    /// GPUSTAT with bits 13 and 31 taken from the beam. Bit 31 is the
    /// parity of the VRAM row on display, zero during VBlank.
    pub(crate) fn status_at(&mut self, beam: Beam) -> u32 {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        if self.fifo.is_empty() && matches!(self.regs.packet, Packet::Command) {
            self.observe_if_uncertain(lookahead::Boundary::Status);
        }
        self.status_for_beam(beam)
    }

    pub(crate) fn status_for_beam(&self, beam: Beam) -> u32 {
        let odd = beam
            .row
            .is_some_and(|row| row ^ (self.regs.display_y & 1 != 0));
        (self.status() & !NONINTERLACED_FIELD)
            | (u32::from(beam.field) << 13)
            | (u32::from(odd) << 31)
    }

    pub(crate) fn video(&self) -> Video {
        self.regs.video
    }

    /// A GPUREAD whose value is discarded: it still advances a readback, but
    /// an unknown latch needs no value.
    pub(crate) fn read_gp0_discarded(&mut self) -> Result<(), BusFault> {
        if matches!(self.regs.packet, Packet::Readback(_)) {
            self.read_gp0().map(drop)
        } else {
            Ok(())
        }
    }

    pub(crate) fn read_gp0(&mut self) -> Result<u32, BusFault> {
        let Packet::Readback(cursor) = &mut self.regs.packet else {
            return match self.regs.read_latch {
                ReadLatch::Word(word) => Ok(word),
                _ => Err(BusFault::Unsupported),
            };
        };
        let (low, high) = cursor.next_pair();
        if cursor.rows_left == 0 {
            self.regs.packet = Packet::Command;
            self.framer = Framer::Command;
        }
        let high = high.unwrap_or((low & !X_MASK) | ((low + 1) & X_MASK));
        self.finish_draws()?;
        self.publish_vram();
        if self.render.failed {
            return Err(BusFault::Unsupported);
        }
        let word = u32::from(self.vram[low]) | (u32::from(self.vram[high]) << 16);
        self.regs.read_latch = ReadLatch::Word(word);
        Ok(word)
    }

    /// Writes a word to the GP0 FIFO. The GPU takes it when it is not
    /// drawing, at once or during a later [`Gpu::advance`].
    ///
    /// Words wait in the FIFO only while the GPU draws: [`Gpu::run`] stops
    /// with words queued only when it is busy. An idle GPU therefore takes
    /// the word directly, and a word written behind others only queues.
    pub(crate) fn write_gp0(&mut self, word: u32) -> Result<(), BusFault> {
        if self.fifo.is_empty() {
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            if !(self.framer == Framer::Command && skips_queue(word)) {
                self.observe_if_uncertain(lookahead::Boundary::Write);
            }
            if self.busy == 0 {
                self.framer.push(word)?;
                self.busy = self.execute(word)?;
                return Ok(());
            }
            if self.framer == Framer::Command && skips_queue(word) {
                return self.execute(word).map(drop);
            }
        }
        if self.fifo.is_full() {
            return Err(BusFault::Unsupported);
        }
        self.framer.push(word)?;
        self.fifo.push(word);
        Ok(())
    }

    /// Whether the GPU is drawing. While it is, it needs [`Gpu::advance`].
    pub(crate) fn busy(&self) -> bool {
        self.busy != 0
    }

    pub(crate) fn ticks_to_event(&self) -> u32 {
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        if let Some(earliest) = self.fifo_deadline() {
            return earliest.max(1);
        }
        if self.busy() { self.busy } else { u32::MAX }
    }

    /// Lets `ticks` system clock ticks of GPU time pass.
    pub(crate) fn advance(&mut self, mut ticks: u32) -> Result<(), BusFault> {
        while self.busy != 0 {
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            if self
                .fifo_deadline()
                .is_some_and(|earliest| ticks >= earliest)
            {
                self.observe_clock(lookahead::Boundary::Fifo);
            }
            if self.busy > ticks {
                self.busy -= ticks;
                return Ok(());
            }
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            self.forget_clock();
            ticks -= self.busy;
            self.busy = 0;
            self.run()?;
        }
        Ok(())
    }

    /// Takes words from the FIFO until one starts drawing. While the GPU
    /// draws it still takes queue-skipping words at a command boundary.
    fn run(&mut self) -> Result<(), BusFault> {
        while let Some(word) = self.fifo.front() {
            let boundary = matches!(self.regs.packet, Packet::Command);
            if self.busy != 0 && !(boundary && skips_queue(word)) {
                break;
            }
            self.fifo.pop();
            let work = self.execute(word)?;
            self.busy = self.busy.saturating_add(work);
        }
        Ok(())
    }

    /// Finishes everything queued, as a guest does by waiting for GPUSTAT
    /// bit 26.
    /// Returns the ticks the GPU spent.
    #[cfg(test)]
    pub(crate) fn finish(&mut self) -> u32 {
        let mut spent = 0;
        while self.busy != 0 {
            spent += self.busy;
            self.advance(self.busy).unwrap();
        }
        spent
    }

    /// Writes one word with the GPU idle and lets it finish what the word
    /// starts, returning the pixels it drew: the synchronous view raster
    /// tests use.
    #[cfg(test)]
    pub(crate) fn write_now(&mut self, word: u32) -> Result<u32, BusFault> {
        self.finish();
        let before = self.drawn;
        self.write_gp0(word)?;
        self.finish();
        Ok(self.drawn.wrapping_sub(before))
    }

    #[cfg(test)]
    pub(crate) fn busy_ticks(&self) -> u32 {
        self.busy
    }

    /// Returns the pixels drawn since the last call.
    #[cfg(test)]
    pub(crate) fn take_drawn(&mut self) -> u32 {
        core::mem::take(&mut self.drawn)
    }

    /// Refresh the protected rows at VBlank entry and latch mode changes
    /// at field start. The display origin is applied when the draw starts.
    pub(crate) fn set_field(&mut self, field: Option<bool>) {
        self.field = field;
    }

    /// Rows of the displayed field are skipped in a 480-line interlaced
    /// field unless E1 bit 10 allows drawing to them.
    fn interlace_skip(&self) -> Option<bool> {
        if self.regs.draw_mode & (1 << 10) != 0 {
            return None;
        }
        self.field.map(|odd| odd ^ (self.regs.display_y & 1 != 0))
    }

    fn execute(&mut self, word: u32) -> Result<u32, BusFault> {
        let mut work = 0;
        self.regs.drawing.skip = self.interlace_skip();
        match self.regs.packet {
            Packet::Command => match word >> 24 {
                // The SCPH-5501 consumed no parameter word and changed no state
                // for 00h, 04h, 08h, 10h, 1Eh, E0h, E7h, E8h and EFh.
                0x00 | 0x04..=0x1e | 0xe0 | 0xe7..=0xef => {}
                0x01 => self.render.invalidate(&mut self.vram, true),
                0x02 => self.regs.packet = Packet::Origin(Rectangle::Fill(rgb555(word))),
                0x1f => {
                    self.regs.irq_edge |= !self.regs.irq;
                    self.regs.irq = true;
                }
                0x20..=0x3f => self.regs.packet = Packet::Polygon(PolygonPacket::new(word)),
                0x40..=0x5f => self.regs.packet = Packet::Line(LinePacket::new(word)),
                0x60..=0x7f => self.regs.packet = Packet::Rectangle(RectanglePacket::new(word)),
                0x80..=0x9f => self.regs.packet = Packet::Copy(CopyPacket::default()),
                0xa0..=0xbf => self.regs.packet = Packet::Origin(Rectangle::Upload),
                0xc0..=0xdf => self.regs.packet = Packet::Origin(Rectangle::Readback),
                // E1 bit 11 selects textures in a second megabyte of VRAM
                // once GP1(09h) allows it; a retail console has none.
                0xe1 if word & (1 << 11) != 0 && self.second_megabyte => {
                    return Err(BusFault::Unsupported);
                }
                0xe1 => self.set_draw_mode(word & 0x37ff),
                0xe2 => self.regs.texture_window = word & 0x000f_ffff,
                0xe3 => self.regs.drawing.top_left = word & 0x000f_ffff,
                0xe4 => self.regs.drawing.bottom_right = word & 0x000f_ffff,
                0xe5 => self.regs.drawing.offset = word & 0x003f_ffff,
                0xe6 => self.regs.mask_bits = word & 3,
                _ => return Err(BusFault::Unsupported),
            },
            Packet::Polygon(ref mut polygon) => match polygon.push(word) {
                PolygonStep::Pending => {}
                PolygonStep::Page(page) => {
                    self.set_draw_mode((self.regs.draw_mode & !TPAGE_MASK) | page);
                }
                PolygonStep::Triangle(vertices) => {
                    let style = Style::new(polygon.op, self.regs.draw_mode, self.regs.mask_bits);
                    let render = &mut self.render;
                    render
                        .batch
                        .begin(raster::DRAW, self.regs.draw_mode, self.regs.mask_bits);
                    render.batch.window = self.regs.texture_window;
                    render.batch.clut = u32::from(polygon.clut & 0x7fff);
                    work = self.regs.drawing.draw(
                        render,
                        &mut self.vram,
                        vertices,
                        style,
                        &mut self.meter,
                    );
                    if polygon.received == polygon.op.vertex_count() {
                        self.regs.packet = Packet::Command;
                    }
                }
            },
            Packet::Line(mut packet) => {
                let (finished, ticks) = packet.push(word, self);
                work = ticks;
                self.regs.packet = if finished {
                    Packet::Command
                } else {
                    Packet::Line(packet)
                };
            }
            Packet::Rectangle(mut packet) => {
                if let Some(size) = packet.push(word) {
                    work = packet.draw(self, size);
                    self.regs.packet = Packet::Command;
                } else {
                    self.regs.packet = Packet::Rectangle(packet);
                }
            }
            Packet::Copy(mut packet) => {
                if let Some(size) = packet.push(word) {
                    work = packet.copy(self, size);
                    self.regs.packet = Packet::Command;
                } else {
                    self.regs.packet = Packet::Copy(packet);
                }
            }
            Packet::Origin(rectangle) => {
                self.regs.packet = Packet::Size {
                    rectangle,
                    origin: word,
                };
            }
            Packet::Size { rectangle, origin } => {
                if matches!(rectangle, Rectangle::Upload | Rectangle::Readback) {
                    self.clear_transfer_texels();
                }
                self.regs.packet = match rectangle {
                    Rectangle::Fill(color) => {
                        work = self.fill(color, origin, word);
                        Packet::Command
                    }
                    Rectangle::Upload => Packet::Upload(ImageCursor::new(origin, word)),
                    Rectangle::Readback => Packet::Readback(ImageCursor::new(origin, word)),
                };
            }
            Packet::Upload(mut cursor) => {
                for pixel in [word as u16, (word >> 16) as u16] {
                    let index = cursor.next_pixel();
                    self.buffer_pixel(index, pixel);
                    if cursor.column == 0 {
                        // The row is complete. After the last row, the high
                        // half of an odd final word is ignored.
                        self.flush_upload();
                        if cursor.rows_left == 0 {
                            break;
                        }
                    }
                }
                self.regs.packet = if cursor.rows_left == 0 {
                    Packet::Command
                } else {
                    Packet::Upload(cursor)
                };
            }
            Packet::Readback(_) => return Err(BusFault::Unsupported),
        }
        if self.render.failed {
            return Err(BusFault::Unsupported);
        }
        #[cfg(test)]
        {
            self.drawn = self.drawn.wrapping_add(work);
        }
        #[cfg(not(test))]
        let _ = work;
        Ok(self.meter.take_ticks())
    }

    /// Buffers one upload pixel and writes out the buffer once it holds 16.
    /// It never holds two rows: the upload arm flushes it at each row's end.
    fn buffer_pixel(&mut self, index: usize, pixel: u16) {
        let buffer = &mut self.upload;
        if buffer.len == 0 {
            buffer.row = index & !X_MASK;
            buffer.x = index & X_MASK;
        }
        buffer.pixels[buffer.len] = pixel;
        buffer.len += 1;
        if buffer.len == buffer.pixels.len() {
            self.flush_upload();
        }
    }

    fn clear_transfer_texels(&mut self) {
        #[cfg(feature = "geometry-timing")]
        self.render.invalidate(&mut self.vram, false);
        #[cfg(not(feature = "geometry-timing"))]
        {
            self.render.finish_textures(&mut self.vram);
            self.render.batch.clear_texels();
        }
    }

    fn flush_upload(&mut self) {
        if self.upload.len == 0 {
            return;
        }
        #[cfg(feature = "geometry-timing")]
        {
            if self.render.preview.is_some() && self.render.resident() {
                // Keep narrow edits on the GPU when staging them would stall
                // on a preceding writer. Bound expansion to at most 512
                // pixels remaining and never split a wider row into draws.
                if matches!(self.regs.packet, Packet::Upload(cursor)
                    if usize::from(cursor.width) == self.upload.len
                    && self.upload.len * usize::from(cursor.rows_left) <= 512)
                    && self.render.try_ordered_upload(
                        &mut self.vram,
                        &self.upload,
                        self.regs.mask_bits,
                    )
                {
                    self.upload.len = 0;
                    return;
                }
                // Native geometry marks destinations at submission. Seal
                // preceding commands but wait only for an actual overlap.
                self.render.finish_preview(&mut self.vram);
                let u = &self.upload;
                // A complete, unmasked upload block needs no old pixels.
                // The tile stays dirty for all its other rows. Readback
                // excludes this row's edit until it has been staged.
                if !(self.regs.mask_bits == 0 && u.len == 16 && u.x.is_multiple_of(16))
                    && let Some(tiles) = self.render.dirty.take_upload_tiles(u.row, u.x, u.len)
                {
                    self.render.resolve(&mut self.vram);
                    self.render.read_dirty(&mut self.vram, tiles);
                }
            } else {
                self.render.flush(&mut self.vram);
                if self.render.resident() {
                    let tiles = core::mem::take(&mut self.render.dirty);
                    self.render.read_dirty(&mut self.vram, tiles);
                }
            }
        }
        #[cfg(not(feature = "geometry-timing"))]
        {
            self.render.flush(&mut self.vram);
            // The reference path can still observe the full CPU mirror.
            self.publish_vram();
        }
        let UploadBuffer {
            row,
            x,
            len,
            pixels,
        } = self.upload;
        self.upload.len = 0;
        self.render.batch.upload_span(row, x, len);
        let pixels = &pixels[..len];
        if self.regs.mask_bits == 0 && x + len <= VRAM_WIDTH {
            self.vram[row + x..row + x + len].copy_from_slice(pixels);
            return;
        }
        for (i, &pixel) in pixels.iter().enumerate() {
            self.transfer_pixel(row | ((x + i) & X_MASK), pixel);
        }
    }

    /// Uploads and copies honor both E6 mask settings; fills ignore them.
    fn transfer_pixel(&mut self, index: usize, pixel: u16) {
        let dst = &mut self.vram[index];
        if self.regs.mask_bits & 2 == 0 || *dst & 0x8000 == 0 {
            *dst = pixel | ((self.regs.mask_bits as u16 & 1) << 15);
        }
    }

    pub(crate) fn write_gp1(&mut self, word: u32) -> Result<(), BusFault> {
        // Command bits 6-7 are ignored: GP1(50h), GP1(90h) and GP1(D0h) read
        // GPU info on the SCPH-5501 exactly as GP1(10h) does.
        match (word >> 24) & 0x3f {
            0x00 => {
                let packet = self.regs.packet;
                self.regs = Registers::default();
                self.regs.packet = packet;
                self.regs.read_latch = ReadLatch::AfterReset;
                self.render.finish_textures(&mut self.vram);
                self.render.batch.clear_cache();
                self.command_reset();
            }
            0x01 => self.command_reset(),
            0x02 => self.regs.irq = false,
            0x03 => self.regs.display_enabled = word & 1 == 0,
            0x04 => self.regs.dma_direction = word & 3,
            0x05 => {
                self.regs.display_x = word as usize & X_MASK;
                self.regs.display_y = (word >> 10) as usize & Y_MASK;
            }
            0x06 => self.regs.video.h_range = word & 0x00ff_ffff,
            0x07 => self.regs.video.v_range = word & 0x000f_ffff,
            // Bit 7 reverses the picture on v1 GPUs only.
            0x08 if word & 0x80 == 0 => self.regs.video.mode = word as u8,
            0x09 => self.second_megabyte = word & 1 != 0,
            0x10..=0x1f => self.info(word)?,
            _ => return Err(BusFault::Unsupported),
        }
        Ok(())
    }

    /// GP1(10h..1Fh). Only the low four bits select a value. Indices 2-5 replace
    /// only their setting's bits of the latch, so the rest of a known latch
    /// shows through; 7 (the GPU version) and 8 replace all of it.
    fn info(&mut self, word: u32) -> Result<(), BusFault> {
        let (value, bits) = match word & 0xf {
            2 => (self.regs.texture_window, 20),
            3 => (self.regs.drawing.top_left, 20),
            4 => (self.regs.drawing.bottom_right, 20),
            5 => (self.regs.drawing.offset, 22),
            7 => (2, 32),
            8 => (0, 32),
            // Indices 0, 1, 6 and 9-F returned zero after a VRAM read but an
            // earlier info value after info reads: not modeled yet.
            _ => return Err(BusFault::Unsupported),
        };
        // An info read during a VRAM readback interleaves with the transfer.
        if self.read_ready() {
            return Err(BusFault::Unsupported);
        }
        let kept = match (bits, self.regs.read_latch) {
            (32, _) | (_, ReadLatch::AfterReset) => 0,
            (_, ReadLatch::Word(word)) => word & (u32::MAX << bits),
            (_, ReadLatch::PowerOn) => return Err(BusFault::Unsupported),
        };
        self.regs.read_latch = ReadLatch::Word(kept | value);
        Ok(())
    }

    fn fill(&mut self, color: u16, origin: u32, size: u32) -> u32 {
        let x = origin as usize & X_MASK & !(FILL_UNIT - 1);
        let y = (origin >> 16) as usize & Y_MASK;
        let width = (size as usize & X_MASK).next_multiple_of(FILL_UNIT);
        let height = (size >> 16) as usize & Y_MASK;
        self.meter.add(cost::fill(width, height));
        if width == 0 || height == 0 {
            return 0;
        }
        #[cfg(feature = "geometry-timing")]
        if self.render.preview.is_some() {
            self.render.batch.begin(raster::DRAW, 0, 0);
            let mut pixels = 0;
            for dy in 0..height {
                if self.regs.drawing.skips((y + dy) as i32) {
                    continue;
                }
                let base = ((y + dy) & Y_MASK) * VRAM_WIDTH;
                let first = width.min(VRAM_WIDTH - x);
                for (address, len) in [(base + x, first), (base, width - first)] {
                    if len == 0 {
                        continue;
                    }
                    let mut span = Span::new(address, len);
                    for (c, channel) in span.base[..3].iter_mut().enumerate() {
                        *channel = i32::from((color >> (5 * c)) & 31) << 15;
                    }
                    self.render.batch.push(span);
                    pixels += len;
                }
            }
            if pixels != 0 {
                self.render.issue_draw(&mut self.vram);
            }
            return pixels as u32;
        }
        self.render.batch.begin(raster::FILL, 0, 0);
        self.render.batch.color = color.into();
        for dy in 0..height {
            if !self.regs.drawing.skips((y + dy) as i32) {
                let base = ((y + dy) & Y_MASK) * VRAM_WIDTH;
                self.render.batch.push(Span::new(base + x, width));
            }
        }
        self.render.submit(&mut self.vram);
        width as u32 * self.render.batch.count
    }

    /// The picture of the reset display mode.
    #[cfg(test)]
    pub(crate) fn scanout_reset(&self, out: &mut [u32; PIXELS]) {
        self.scanout(Video::RESET, WIDTH, out);
    }

    /// The field protected from new draws is stable for scanout. Its row
    /// parity is relative to the display origin, even when that origin is
    /// odd. Full-frame drawing and RGB24 uploads already supply both rows.
    fn protected_field(&self, video: Video) -> Option<bool> {
        if video.double() && !video.depth24() && self.regs.draw_mode & (1 << 10) == 0 {
            self.field
        } else {
            None
        }
    }

    pub(crate) fn scanout_source(&self, video: Video, blank: bool) -> (&[u16], [u32; 4]) {
        (
            &self.vram,
            [
                self.regs.display_x as u32,
                self.regs.display_y as u32,
                u32::from(video.depth24()),
                if !self.regs.display_enabled || blank {
                    0
                } else if let Some(odd) = self.protected_field(video) {
                    3 | (u32::from(odd) << 2)
                } else {
                    1
                },
            ],
        )
    }

    /// Drawing and scanout share a native VRAM buffer. Whichever needs it
    /// first consumes the rows changed by the CPU since the last upload.
    pub(crate) fn scanout_staging(&mut self) -> (&[u16], &mut Batch) {
        (&self.vram, &mut self.render.batch)
    }

    /// Packs `out.len() / width` rows of `width` pixels from the display
    /// start. A 24-bit pixel takes three bytes, red first; the display start
    /// X counts halfwords, so each pair of pixels takes three halfwords.
    #[cfg(any(test, feature = "reference"))]
    pub(crate) fn scanout(&self, video: Video, width: usize, out: &mut [u32]) {
        if !self.regs.display_enabled {
            out.fill(0);
            return;
        }
        let x = self.regs.display_x;
        let field = self.protected_field(video);
        let height = out.len() / width;
        for (dy, dst) in out.chunks_exact_mut(width).enumerate() {
            if let Some(odd) = field
                && dy % 2 != usize::from(odd)
            {
                // Linear bob. Replicate the nearest line at a display edge
                // instead of wrapping into an unrelated VRAM region.
                let above = if dy == 0 { 1 } else { dy - 1 };
                let below = if dy + 1 == height { above } else { dy + 1 };
                let at = |y| ((self.regs.display_y + y) & Y_MASK) * VRAM_WIDTH;
                let (a, b) = (at(above), at(below));
                for (dx, pixel) in dst.iter_mut().enumerate() {
                    let column = (x + dx) & X_MASK;
                    let p = xrgb8888(self.vram[a + column]);
                    let q = xrgb8888(self.vram[b + column]);
                    *pixel = (p | q) - (((p ^ q) & 0x00fe_fefe) >> 1);
                }
                continue;
            }
            let base = ((self.regs.display_y + dy) & Y_MASK) * VRAM_WIDTH;
            let row = &self.vram[base..base + VRAM_WIDTH];
            if video.depth24() {
                let mut h = x;
                for pair in dst.as_chunks_mut::<2>().0 {
                    let a = u32::from(row[h & X_MASK]);
                    let b = u32::from(row[(h + 1) & X_MASK]);
                    let c = u32::from(row[(h + 2) & X_MASK]);
                    pair[0] = ((a & 0xff) << 16) | (a & 0xff00) | (b & 0xff);
                    pair[1] = ((b & 0xff00) << 8) | ((c & 0xff) << 8) | (c >> 8);
                    h += 3;
                }
            } else {
                // Up to the end of the row, then wrapped to its start.
                let first = width.min(VRAM_WIDTH - x);
                let (head, tail) = dst.split_at_mut(first);
                for (output, &pixel) in head.iter_mut().zip(&row[x..x + first]) {
                    *output = xrgb8888(pixel);
                }
                for (output, &pixel) in tail.iter_mut().zip(row) {
                    *output = xrgb8888(pixel);
                }
            }
        }
    }
}

impl crate::devices::dma::GpuPort for Gpu {
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn wants_draw_preview(&self) -> bool {
        self.preview_decoder.is_some()
            && self.render.preview.as_ref().is_some_and(|p| {
                (p.draws.is_empty() || p.draws.consumed == p.draws.len()) && p.can_retry
            })
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn preview_words(&mut self, words: impl Iterator<Item = u32>) {
        self.preview_dma_words(words);
    }
    fn dma_ready(&self, from_ram: bool) -> bool {
        self.dma_ready(from_ram)
    }
    fn dma_polygon(&mut self, words: &[[u8; 4]]) -> Result<bool, BusFault> {
        // Receipt-driven clocks need to observe individual FIFO writes.
        if cfg!(all(
            feature = "gpu-timing",
            not(feature = "geometry-timing")
        )) || self.busy()
            || !self.fifo.is_empty()
            || self.framer != Framer::Command
            || !matches!(self.regs.packet, Packet::Command)
        {
            return Ok(false);
        }
        let Some((first, tail)) = words.split_first() else {
            return Ok(false);
        };
        if !matches!(first[3], 0x20..=0x3f) {
            return Ok(false);
        }
        let mut frame = self.framer;
        frame.push(u32::from_le_bytes(*first))?;
        if !matches!(frame, Framer::Fixed { left, .. } if usize::from(left) == tail.len()) {
            return Ok(false);
        }
        // A quad can start drawing on vertex three. Deliver each following
        // word at its own clock, including any intervening FIFO transitions.
        self.write_gp0(u32::from_le_bytes(*first))?;
        for word in tail {
            self.advance(1)?;
            self.write_gp0(u32::from_le_bytes(*word))?;
        }
        // The board charges the whole grant after returning. Only the
        // final word's tick remains to be applied to an active draw.
        if self.busy() {
            self.busy += tail.len() as u32;
        }
        Ok(true)
    }

    fn dma_write_prefix(&self) -> u32 {
        // Exact receipts may shorten the deadline when observing the FIFO.
        if cfg!(all(
            feature = "gpu-timing",
            not(feature = "geometry-timing")
        )) {
            return 0;
        }
        match self.framer {
            Framer::Upload { left } if !self.busy() && self.fifo.is_empty() => left - 1,
            Framer::Fixed { left, .. } if !self.busy() => {
                // A quad starts drawing after its third vertex. The fourth
                // vertex can occupy up to three words.
                let tail = match self.regs.packet {
                    Packet::Polygon(p) if p.op.vertex_count() == 4 => 4,
                    _ => 1,
                };
                u32::from(left).saturating_sub(tail)
            }
            Framer::Fixed { left, .. } if self.busy() => self.fifo.free().min(u32::from(left)),
            Framer::Upload { left } if self.busy() => self.fifo.free().min(left),
            _ => 0,
        }
    }
    fn dma_word_ready(&self, from_ram: bool) -> bool {
        self.dma_word_ready(from_ram)
    }
    fn write_gp0(&mut self, word: u32) -> Result<(), BusFault> {
        self.write_gp0(word)
    }
    fn read_gp0(&mut self) -> Result<u32, BusFault> {
        self.read_gp0()
    }
}

fn rgb555(word: u32) -> u16 {
    let r = (word >> 3) & 31;
    let g = (word >> 11) & 31;
    let b = (word >> 19) & 31;
    (r | (g << 5) | (b << 10)) as u16
}

fn signed11(bits: u32) -> i32 {
    ((bits & 0x7ff) as i32 ^ 0x400) - 0x400
}

#[cfg(any(test, feature = "reference"))]
fn xrgb8888(pixel: u16) -> u32 {
    fn expand(bits: u16) -> u32 {
        let c = u32::from(bits & 31);
        (c << 3) | (c >> 2)
    }
    (expand(pixel) << 16) | (expand(pixel >> 5) << 8) | expand(pixel >> 10)
}

emu_common::state_fields!(
    ImageCursor,
    origin_x, y, column, width, rows_left; |s| s.valid_state()
);

impl ImageCursor {
    fn valid_state(&self) -> bool {
        usize::from(self.origin_x) < VRAM_WIDTH
            && usize::from(self.y) <= Y_MASK
            && (1..=1024).contains(&self.width)
            && self.column < self.width
            && (1..=512).contains(&self.rows_left)
    }
}

emu_common::state_fields!(
    UploadBuffer,
    row, x, len, pixels;
    |s| s.row < VRAM_WIDTH * (Y_MASK + 1) && s.row.is_multiple_of(VRAM_WIDTH) && s.x <= X_MASK && s.len < 16
);

emu_common::state_enum!(Rectangle, 0 => Fill(color), 1 => Upload, 2 => Readback);

emu_common::state_enum!(PolygonWord, 0 => Color, 1 => Position, 2 => Uv(xy));

emu_common::state_fields!(PolygonOp, 0);

impl Default for PolygonPacket {
    fn default() -> Self {
        Self::new(0)
    }
}

emu_common::state_fields!(
    PolygonPacket,
    previous, next, color, clut, received, op;
    |s| s.received < s.op.vertex_count()
);

emu_common::state_enum!(Packet, 0 => Command, 1 => Polygon(p), 2 => Line(p), 3 => Rectangle(p), 4 => Copy(p), 5 => Origin(r), 6 => Size {rectangle,origin}, 7 => Upload(p), 8 => Readback(p));

emu_common::state_enum!(ReadLatch, 0 => PowerOn, 1 => AfterReset, 2 => Word(word));

emu_common::state_fields!(
    Registers,
    packet, drawing, draw_mode, texture_window, dma_direction, mask_bits, display_enabled,
    display_x, display_y, video, read_latch, irq, irq_edge;
    |s| s.display_x <= X_MASK && s.display_y <= Y_MASK && s.dma_direction < 4
);

impl emu_common::state::State for Gpu {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        // A field may already have been published while native draws are still
        // running. Both serialization and restore need exclusive guest state.
        if self.render.visibility == raster::VramVisibility::OnContextDestroy {
            self.finish_draws()
                .map_err(|_| emu_common::state::InvalidState)?;
        }
        #[cfg(feature = "gpu-timing")]
        if self.render.preview.as_ref().is_some_and(|p| p.has_work()) {
            return Err(emu_common::state::InvalidState);
        }
        self.regs.state(stream)?;
        self.upload.state(stream)?;
        self.fifo.state(stream)?;
        self.framer.state(stream)?;
        self.busy.state(stream)?;
        self.meter.state(stream)?;
        self.field.state(stream)?;
        self.second_megabyte.state(stream)?;
        if stream.reading() {
            #[cfg(feature = "geometry-timing")]
            {
                self.render.cache_seed = true;
                self.render.pending_clear = 0;
            }
            self.render.dirty = raster::VramTiles::default();
        } else {
            self.publish_vram();
        }
        stream.words(&mut self.vram)?;
        let render = &mut self.render;
        if render.failed
            || render.in_flight.is_some()
            || render.queued.as_ref().is_some_and(|b| b.count != 0)
            || render
                .pending
                .as_ref()
                .is_some_and(|list| list.batch.count != 0)
        {
            return Err(emu_common::state::InvalidState);
        }
        let renderer = render
            .renderer
            .as_mut()
            .ok_or(emu_common::state::InvalidState)?;
        renderer.cache_state(&mut render.batch, stream)?;
        if stream.reading() {
            render.batch.upload_all();
        }
        if stream.reading()
            && matches!(
                self.framer,
                Framer::Fixed { left: 0, .. } | Framer::Upload { left: 0 }
            )
        {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}
