use crate::raster::{Batch, DrawStats, copy_vram};
use core::{
    ffi::{c_char, c_void},
    ptr::NonNull,
};
use obelisk_abi::retropal_metal::{Render, Submit};
use std::ffi::CString;

// The Objective-C encoder consumes this descriptor synchronously. Only the
// slot buffer and private command data remain in flight after encoding.
#[repr(C)]
struct MetalUpload {
    source: *const u16,
    count: usize,
    regions: [[u32; 3]; Batch::MAX_UPLOAD_RUNS],
}

impl MetalUpload {
    fn prepare(vram: &[u16], batch: &mut Batch) -> (Self, usize) {
        let mut upload = Self {
            source: vram.as_ptr(),
            count: 0,
            regions: [[0; 3]; Batch::MAX_UPLOAD_RUNS],
        };
        let bytes = batch.packed_uploads(|src, dst, size| {
            upload.regions[upload.count] = [src as u32, dst as u32, size as u32];
            upload.count += 1;
        });
        (upload, bytes)
    }
}

unsafe extern "C" {
    fn ob_metal_create(
        source: *const c_char,
        raster: *const c_char,
        fill: *const c_char,
        copy: *const c_char,
        parallel_draw: *const c_char,
        batch_bytes: usize,
        slot_count: u32,
        timing: *const *const c_char,
        shuffle_prefix: *const c_char,
        scratch_bytes: usize,
    ) -> *mut c_void;
    fn ob_metal_queue(objects: *mut c_void) -> *mut c_void;
    fn ob_metal_destroy(objects: *mut c_void);
    fn ob_metal_draw(
        objects: *mut c_void,
        batch: *const crate::raster::Batch,
        slot: u32,
        seed_cache: bool,
        cache_gap: *const usize,
        parts: *const [usize; 2],
        transfer_rows: u32,
        copy: bool,
        draw_groups: u32,
        material_offset: usize,
        timing_groups: *const u32,
        upload: *const MetalUpload,
    ) -> *mut c_void;
    fn ob_metal_upload(objects: *mut c_void, slot: u32, upload: *const MetalUpload) -> *mut c_void;
    fn ob_metal_wait(command: *mut c_void, gpu_seconds: *mut f64, unfinished: *mut bool) -> bool;
    fn ob_metal_readback(
        objects: *mut c_void,
        batch: *mut crate::raster::Batch,
        bytes: usize,
        receipts: *const usize,
        cache_snapshot: bool,
    ) -> *const u16;
    fn ob_metal_stage(objects: *mut c_void, changed: *const u16, offset: usize, bytes: usize);
    fn ob_metal_encode(
        objects: *mut c_void,
        display: *const u32,
        command: *mut c_void,
        target: *mut c_void,
        timing_command: *mut *mut c_void,
    ) -> bool;
    fn ob_metal_finished_duration(command: *mut c_void) -> f64;
}

pub enum Presenter {
    Synchronous(Render),
    Queued(Submit),
}

pub struct Scanout {
    stats: Option<DrawStats>,
    cache_live: bool,
    objects: NonNull<c_void>,
    presenter: Presenter,
    scans: [Option<NonNull<c_void>>; 2],
    scan_cursor: usize,
    pending: [Option<NonNull<c_void>>; crate::raster::DRAW_SLOTS],
    cursor: usize,
}

// Metal objects can move between threads. Staging and submission both require
// exclusive access to the renderer. In-flight commands own their Metal buffers.
unsafe impl Send for Scanout {}

impl Scanout {
    /// # Safety
    /// The frontend must implement the negotiated RetroPal Metal contract.
    pub unsafe fn new(presenter: Presenter, profile: bool) -> Option<Self> {
        let shader = CString::new(concat!(
            include_str!("metal/fullscreen.metal"),
            "\n",
            include_str!("metal/scanout.metal")
        ))
        .ok()?;
        #[cfg(not(feature = "gpu-timing"))]
        let serial = include_str!("metal/raster.metal");
        #[cfg(feature = "geometry-timing")]
        let serial = include_str!("metal/geometry_serial.metal");
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        let serial = include_str!("metal/timing_serial.metal");
        let raster = CString::new(serial).ok()?;
        let parallel_draw = CString::new(include_str!("metal/draw.metal")).ok()?;
        let fill = CString::new(include_str!("metal/fill.metal")).ok()?;
        let copy = CString::new(include_str!("metal/copy.metal")).ok()?;
        #[cfg(feature = "geometry-timing")]
        let timing = [
            CString::new(include_str!("metal/geometry_bin.metal")).ok()?,
            CString::new(include_str!("metal/geometry_prefix.metal")).ok()?,
            CString::default(),
            CString::new(include_str!("metal/geometry_shade.metal")).ok()?,
        ];
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        let timing = [
            CString::new(include_str!("metal/timing_bin.metal")).ok()?,
            CString::new(include_str!("metal/timing_prefix.metal")).ok()?,
            CString::new(include_str!("metal/timing_resolve.metal")).ok()?,
            CString::new(include_str!("metal/timing_shade.metal")).ok()?,
        ];
        #[cfg(feature = "gpu-timing")]
        let sources = timing.each_ref().map(|s| s.as_ptr());
        #[cfg(feature = "geometry-timing")]
        let shuffle_prefix = concat!(include_str!("metal/geometry_prefix_shuffle.metal"), "\0")
            .as_ptr()
            .cast::<c_char>();
        #[cfg(not(feature = "geometry-timing"))]
        let shuffle_prefix = core::ptr::null();
        #[cfg(feature = "gpu-timing")]
        let (timing_ptr, scratch_bytes) = (
            sources.as_ptr(),
            crate::raster::SCRATCH_BYTES + crate::raster::Batch::CACHE_END
                - crate::raster::Batch::CACHE_START,
        );
        #[cfg(not(feature = "gpu-timing"))]
        let (timing_ptr, scratch_bytes) = (core::ptr::null(), 0);
        Some(Self {
            cache_live: false,
            objects: NonNull::new(unsafe {
                ob_metal_create(
                    shader.as_ptr(),
                    raster.as_ptr(),
                    fill.as_ptr(),
                    copy.as_ptr(),
                    parallel_draw.as_ptr(),
                    size_of::<crate::raster::Batch>(),
                    crate::raster::DRAW_SLOTS as u32,
                    timing_ptr,
                    shuffle_prefix,
                    scratch_bytes,
                )
            })?,
            presenter,
            scans: [None; 2],
            scan_cursor: 0,
            stats: profile.then(DrawStats::default),
            pending: [None; crate::raster::DRAW_SLOTS],
            cursor: 0,
        })
    }

    pub fn take_stats(&mut self) -> DrawStats {
        self.stats.as_mut().map(core::mem::take).unwrap_or_default()
    }

    fn can_queue_upload(&self, batch: &Batch) -> bool {
        cfg!(feature = "geometry-timing")
            && batch.has_upload()
            && matches!(self.presenter, Presenter::Queued(_))
            && self.pending.iter().any(Option::is_some)
            && batch.queued_upload_runs().is_some()
    }

    pub fn stage(&mut self, vram: &[u16], uploads: &mut Batch) -> bool {
        assert_eq!(vram.len(), 1024 * 512);
        if !uploads.has_upload() {
            return true;
        }
        let bytes = if self.can_queue_upload(uploads) {
            // A pending writer is already tracked by the core. The same
            // resolve will retire the edit, including a standalone stage.
            let slot = self.cursor;
            if !self.wait_slot(slot) {
                return false;
            }
            let (upload, bytes) = MetalUpload::prepare(vram, uploads);
            self.pending[slot] = NonNull::new(unsafe {
                ob_metal_upload(self.objects.as_ptr(), slot as u32, &upload)
            });
            if self.pending[slot].is_none() {
                return false;
            }
            self.cursor = (slot + 1) % self.pending.len();
            if let Some(stats) = &mut self.stats {
                stats.queued_uploads += 1;
                stats.queued_upload_bytes += bytes as u64;
            }
            bytes
        } else {
            if !self.drain_slots() {
                return false;
            }
            self.upload_vram(vram, uploads)
        };
        if let Some(stats) = &mut self.stats {
            stats.stage_bytes += bytes as u64;
        }
        true
    }

    fn record_scan(&mut self, seconds: f64) {
        if let Some(stats) = &mut self.stats
            && seconds > 0.0
        {
            stats.timed_scanouts += 1;
            stats.scanout_ns += (seconds * 1e9) as u64;
        }
    }

    fn retire_scan(&mut self, slot: usize) -> bool {
        let Some(command) = self.scans[slot].take() else {
            return true;
        };
        let mut seconds = 0.0;
        // Only successful V2 submissions enter this ring. Waiting also
        // releases the +1 command reference returned by ob_metal_encode.
        let ok =
            unsafe { ob_metal_wait(command.as_ptr(), &raw mut seconds, core::ptr::null_mut()) };
        self.record_scan(seconds);
        ok
    }

    fn drain_scans(&mut self) {
        for slot in 0..self.scans.len() {
            // Even a failed scanout has retired and stopped reading VRAM.
            self.retire_scan(slot);
        }
    }

    fn upload_vram(&mut self, vram: &[u16], batch: &mut crate::raster::Batch) -> usize {
        if !batch.has_upload() {
            return 0;
        }
        // The shared CPU mapping is outside Metal's queue ordering.
        self.drain_scans();
        batch.drain_uploads(|range| {
            let changed = &vram[range.clone()];
            unsafe {
                ob_metal_stage(
                    self.objects.as_ptr(),
                    changed.as_ptr(),
                    range.start * 2,
                    size_of_val(changed),
                );
            }
        })
    }

    pub fn present(&mut self, width: u32, height: u32, display: [u32; 4]) -> bool {
        // Only a V2 submit commits on our exact command queue before
        // returning. A V1 callback may encode on an unrelated queue.
        let queued = matches!(self.presenter, Presenter::Queued(_));
        if !queued && self.pending.iter().any(Option::is_some) {
            return false;
        }
        struct Frame {
            objects: NonNull<c_void>,
            display: [u32; 4],
            timing_command: *mut *mut c_void,
        }
        unsafe extern "C" fn encode(
            context: *mut c_void,
            command: *mut c_void,
            target: *mut c_void,
        ) -> bool {
            let frame = unsafe { &*context.cast::<Frame>() };
            unsafe {
                ob_metal_encode(
                    frame.objects.as_ptr(),
                    frame.display.as_ptr(),
                    command,
                    target,
                    frame.timing_command,
                )
            }
        }
        if queued && !self.retire_scan(self.scan_cursor) {
            return false;
        }
        let mut command = core::ptr::null_mut();
        let mut frame = Frame {
            objects: self.objects,
            display,
            timing_command: if queued || self.stats.is_some() {
                &raw mut command
            } else {
                core::ptr::null_mut()
            },
        };
        let context = (&raw mut frame).cast();
        let ok = unsafe {
            match self.presenter {
                Presenter::Synchronous(render) => render(width, height, encode, context),
                Presenter::Queued(submit) => submit(
                    width,
                    height,
                    ob_metal_queue(self.objects.as_ptr()),
                    encode,
                    context,
                ),
            }
        };
        if queued && ok {
            let Some(cb) = NonNull::new(command) else {
                return false;
            };
            self.scans[self.scan_cursor] = Some(cb);
            self.scan_cursor = (self.scan_cursor + 1) % self.scans.len();
        } else if !command.is_null() {
            // An encode may succeed just before backgrounding cancels a
            // submit. Release without waiting on an uncommitted command.
            self.record_scan(unsafe { ob_metal_finished_duration(command) });
        }
        ok
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        self.drain_scans();
        for cb in self.pending.iter_mut().filter_map(Option::take) {
            unsafe {
                ob_metal_wait(cb.as_ptr(), core::ptr::null_mut(), core::ptr::null_mut());
            }
        }
        unsafe { ob_metal_destroy(self.objects.as_ptr()) }
    }
}

impl Scanout {
    fn enqueue_batch(
        &mut self,
        vram: &[u16],
        batch: &mut crate::raster::Batch,
    ) -> Option<core::ops::Range<usize>> {
        if vram.len() != 1024 * 512 {
            return None;
        }
        let start = self.stats.as_ref().map(|_| std::time::Instant::now());
        let written = batch.written()?;
        let passes = batch.timing_groups();
        let parts = batch.uploads();
        let slot = self.cursor;
        self.cursor = (slot + 1) % self.pending.len();
        let seed = cfg!(feature = "geometry-timing") && (!self.cache_live || batch.seed_cache);
        let queue_upload = !seed && self.can_queue_upload(batch);
        if (seed || (batch.has_upload() && !queue_upload)) && !self.drain_slots() {
            return None;
        }
        if !self.wait_slot(slot) {
            return None;
        }
        let (edit, uploaded) = if queue_upload {
            let (upload, bytes) = MetalUpload::prepare(vram, batch);
            (Some(upload), bytes)
        } else {
            (None, self.upload_vram(vram, batch))
        };
        self.pending[slot] = NonNull::new(unsafe {
            ob_metal_draw(
                self.objects.as_ptr(),
                batch,
                slot as u32,
                seed,
                if cfg!(feature = "geometry-timing") {
                    [
                        crate::raster::Batch::CACHE_START,
                        crate::raster::Batch::CACHE_END,
                    ]
                } else {
                    [0, 0]
                }
                .as_ptr(),
                parts.as_ptr(),
                batch.parallel_transfer_rows(),
                batch.kind == crate::raster::COPY,
                batch.draw_groups,
                crate::raster::Batch::MATERIAL_OFFSET,
                passes.as_ref().map_or(core::ptr::null(), |p| p.as_ptr()),
                edit.as_ref().map_or(core::ptr::null(), core::ptr::from_ref),
            )
        });
        self.cache_live |= self.pending[slot].is_some();
        if self.pending[slot].is_some()
            && let (Some(start), Some(stats)) = (start, &mut self.stats)
        {
            stats.enqueue_host_ns += start.elapsed().as_nanos() as u64;
            stats.submitted(batch, uploaded, parts);
            if queue_upload {
                stats.queued_uploads += 1;
                stats.queued_upload_bytes += uploaded as u64;
            }
        }
        self.pending[slot].map(|_| written)
    }
}

impl crate::raster::Rasterizer for Scanout {
    fn snapshot_cache(&mut self, batch: &mut crate::raster::Batch) -> bool {
        if self.pending.iter().any(Option::is_some) {
            return false;
        }
        if self.cache_live {
            let start = crate::raster::Batch::CACHE_START;
            let range = [start, crate::raster::Batch::CACHE_END - start];
            unsafe {
                ob_metal_readback(self.objects.as_ptr(), batch, 0, range.as_ptr(), true);
            }
        }
        true
    }

    fn vram_visibility(&self) -> crate::raster::VramVisibility {
        use crate::raster::VramVisibility;
        if !crate::raster::RESIDENT_VRAM {
            VramVisibility::Immediate
        } else if cfg!(feature = "geometry-timing")
            && matches!(self.presenter, Presenter::Queued(_))
        {
            VramVisibility::OnContextDestroy
        } else {
            VramVisibility::OnCpuRead
        }
    }

    fn read_tiles(&mut self, vram: &mut [u16], tiles: &crate::raster::VramTiles) -> bool {
        if self.pending.iter().any(Option::is_some) || vram.len() != 1024 * 512 {
            return false;
        }
        // The single native writer has retired and the renderer lock excludes another submit.
        let pixels = unsafe {
            core::slice::from_raw_parts(
                ob_metal_readback(
                    self.objects.as_ptr(),
                    core::ptr::null_mut(),
                    0,
                    [0, 0].as_ptr(),
                    false,
                ),
                vram.len(),
            )
        };
        tiles.copy_pixels(pixels, vram, self.stats.as_mut());
        true
    }

    #[cfg(feature = "gpu-timing")]
    fn trace_timing_wait(&mut self, field_end: bool) {
        if let Some(stats) = &mut self.stats {
            stats.timing_field_end = Some(field_end);
        }
    }

    #[cfg(feature = "gpu-timing")]
    fn supports_texture_timing(&self) -> bool {
        true
    }

    fn uses_batch_cache(&self) -> bool {
        true
    }

    fn execute(&mut self, vram: &mut [u16], batch: &mut crate::raster::Batch) -> bool {
        let Some(written) = self.enqueue(vram, batch) else {
            return false;
        };
        let bytes = if !cfg!(feature = "geometry-timing")
            && batch.draw_groups == 0
            && batch.parallel_transfer_rows() == 0
        {
            batch.result_len()
        } else {
            0
        };
        self.complete(vram, written, batch, bytes)
    }

    fn enqueue(
        &mut self,
        vram: &mut [u16],
        batch: &mut crate::raster::Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.enqueue_batch(vram, batch)
    }
    #[cfg(feature = "gpu-timing")]
    fn enqueue_timing(
        &mut self,
        source: &[u16],
        batch: &mut crate::raster::Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.enqueue_batch(source, batch)
    }

    #[cfg(feature = "gpu-timing")]
    fn resolve_timing(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: &mut crate::raster::Batch,
    ) -> bool {
        self.complete(vram, written, batch, batch.result_len())
    }

    fn resolve(&mut self, vram: &mut [u16], written: core::ops::Range<usize>) -> bool {
        self.complete(vram, written, core::ptr::null_mut(), 0)
    }
}

impl Scanout {
    fn drain_slots(&mut self) -> bool {
        (0..self.pending.len()).all(|i| self.wait_slot((self.cursor + i) % self.pending.len()))
    }
    fn wait_slot(&mut self, slot: usize) -> bool {
        let Some(cb) = self.pending[slot].take() else {
            return true;
        };
        let mut seconds = 0.0;
        let out = if self.stats.is_some() {
            &raw mut seconds
        } else {
            core::ptr::null_mut()
        };
        let start = self.stats.as_ref().map(|_| std::time::Instant::now());
        let mut unfinished = false;
        let sampled = self
            .stats
            .as_ref()
            .is_some_and(|s| s.timing_field_end.is_some());
        let pending = if sampled {
            &raw mut unfinished
        } else {
            core::ptr::null_mut()
        };
        if !unsafe { ob_metal_wait(cb.as_ptr(), out, pending) } {
            return false;
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.record_wait(
                start.elapsed().as_nanos() as u64,
                sampled.then_some(unfinished),
            );
        }
        if seconds > 0.0
            && let Some(stats) = &mut self.stats
        {
            stats.draw_ns += (seconds * 1e9) as u64;
            stats.timed_draws += 1;
        }
        true
    }
    fn complete(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: *mut crate::raster::Batch,
        bytes: usize,
    ) -> bool {
        if vram.len() != 1024 * 512 || written.end > vram.len() {
            return false;
        }
        let start = self.stats.as_ref().map(|_| std::time::Instant::now());
        if !self.drain_slots() {
            return false;
        }
        // The renderer owns this shared Metal buffer until Drop. The single
        // outstanding writer completed above and the next draw needs &mut self.
        let pixels = unsafe {
            let receipts = batch
                .as_ref()
                .filter(|_| bytes != 0)
                .map_or([0, 0], |b| b.receipt_range());
            let ptr = ob_metal_readback(
                self.objects.as_ptr(),
                batch,
                bytes,
                receipts.as_ptr(),
                false,
            );
            core::slice::from_raw_parts(ptr, vram.len())
        };
        if !crate::raster::RESIDENT_VRAM {
            copy_vram(pixels, vram, written, None, self.stats.as_mut());
        } else if let Some(stats) = &mut self.stats {
            stats.enclosing_bytes += (written.len() * 2) as u64;
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.resolve_host_ns += start.elapsed().as_nanos() as u64;
        }
        true
    }
}
