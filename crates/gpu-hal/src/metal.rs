use crate::gs::{GS_DRAW_LANES, REGIONS};
use crate::raster::{Batch, DrawStats, DrawWait, copy_vram};
use core::{
    ffi::{c_char, c_void},
    ptr::NonNull,
};
use obelisk_abi::retropal_metal::{Encode, Render, Submit};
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
        paired: *const c_char,
        raster: *const c_char,
        fill: *const c_char,
        copy: *const c_char,
        parallel_draw: *const c_char,
        batch_bytes: usize,
        slot_count: u32,
        timing: *const *const c_char,
        shuffle_prefix: *const c_char,
        scratch_bytes: usize,
        cache_bytes: usize,
        gs_bytes: usize,
        max_lanes: u32,
    ) -> *mut c_void;
    fn ob_metal_now() -> u64;
    fn ob_metal_take_draw(objects: *mut c_void) -> *mut c_void;
    fn ob_metal_release_draw(command: *mut c_void, times: *mut [u64; 2]);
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
        copy_ns: *mut u64,
    ) -> *mut c_void;
    fn ob_metal_upload(objects: *mut c_void, slot: u32, upload: *const MetalUpload) -> *mut c_void;
    fn ob_metal_wait(
        command: *mut c_void,
        commit: bool,
        times: *mut [u64; 2],
        unfinished: *mut bool,
    ) -> bool;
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
    fn ob_metal_available() -> bool;
    fn ob_metal_gs_vram(objects: *mut c_void) -> *const u8;
    fn ob_metal_submit_gs(
        objects: *mut c_void,
        copies: *const [u32; 3],
        copy_count: usize,
        passes: *const [u32; 4],
        pass_count: usize,
    ) -> *mut c_void;
    fn ob_metal_gs_timing(objects: *mut c_void, enable: bool);
    fn ob_metal_take_gs_time(objects: *mut c_void, out: *mut u64);
    #[cfg(test)]
    pub(crate) fn ob_metal_headless_queue() -> *mut c_void;
    pub(crate) fn ob_metal_headless_submit(
        width: u32,
        height: u32,
        queue: *mut c_void,
        encode: Encode,
        context: *mut c_void,
    ) -> bool;
    pub(crate) fn ob_metal_headless_take(
        queue: *mut c_void,
        pixels: *mut u32,
        capacity: usize,
    ) -> usize;
}

pub enum Presenter {
    Synchronous(Render),
    Queued(Submit),
}

#[derive(Default)]
struct ScanSample {
    draw: Option<NonNull<c_void>>,
    encoded: u64,
}

impl ScanSample {
    fn finish(&mut self, stats: &mut DrawStats, [scan, end]: [u64; 2]) {
        let Some(draw) = self.draw.take() else { return };
        let mut times = [0; 2];
        unsafe { ob_metal_release_draw(draw.as_ptr(), &raw mut times) };
        let [start, done] = times;
        if start == 0
            || done < start
            || scan < done
            || end < scan
            || self.encoded == 0
            || scan < self.encoded
        {
            return;
        }
        // Same queue and host timebase. Count only complete ordered pairs.
        stats.paired_scans += 1;
        stats.last_draw_ns += done - start;
        stats.paired_scan_ns += end - scan;
        stats.encoded_to_scan_ns += scan - self.encoded;
        stats.before_draw_ns += start.saturating_sub(self.encoded);
        stats.draw_tail_ns += done.saturating_sub(self.encoded);
        stats.draw_to_scan_gap_ns += scan - done.max(self.encoded);
    }
}

impl Drop for ScanSample {
    fn drop(&mut self) {
        if let Some(draw) = self.draw.take() {
            unsafe { ob_metal_release_draw(draw.as_ptr(), core::ptr::null_mut()) };
        }
    }
}

pub struct Scanout {
    gs: bool,
    needs_vram: bool,
    gs_submission: crate::gs::Submission,
    /// The command buffer that reads each region of the GS buffer.
    gs_work: [Option<NonNull<c_void>>; REGIONS],
    /// DISPFB1, DISPFB2 and BGCOLOR of the staged field.
    crtc: [u64; 3],
    staged_ns: u64,
    queued_ns: u64,
    staged_sample: ScanSample,
    samples: [ScanSample; 2],
    stats: Option<DrawStats>,
    cache_live: bool,
    encoding_failed: bool,
    objects: NonNull<c_void>,
    presenter: Presenter,
    scans: [Option<NonNull<c_void>>; 2],
    field: u64,
    origins: [u64; crate::raster::DRAW_SLOTS],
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
        unsafe { Self::for_console(presenter, profile, false) }
    }

    /// # Safety
    /// The frontend must implement the negotiated RetroPal Metal contract.
    pub unsafe fn for_console(presenter: Presenter, profile: bool, gs: bool) -> Option<Self> {
        unsafe { Self::create(presenter, profile, gs, GS_DRAW_LANES) }
    }

    /// `max_lanes` below [`GS_DRAW_LANES`] runs the GS draw kernel with 64
    /// lanes even where the device can run all of them.
    ///
    /// # Safety
    /// Same contract as [`Self::for_console`].
    pub(crate) unsafe fn create(
        presenter: Presenter,
        profile: bool,
        gs: bool,
        max_lanes: u32,
    ) -> Option<Self> {
        let shader = CString::new(if gs {
            concat!(
                include_str!("metal/fullscreen.metal"),
                "\n",
                include_str!(concat!(env!("OUT_DIR"), "/gs_scanout.metal"))
            )
        } else {
            concat!(
                include_str!("metal/fullscreen.metal"),
                "\n",
                include_str!(concat!(env!("OUT_DIR"), "/scanout.metal"))
            )
        })
        .ok()?;
        #[cfg(not(feature = "gpu-timing"))]
        let serial = include_str!(concat!(env!("OUT_DIR"), "/raster.metal"));
        #[cfg(feature = "geometry-timing")]
        let serial = include_str!(concat!(env!("OUT_DIR"), "/geometry_serial.metal"));
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        let serial = include_str!(concat!(env!("OUT_DIR"), "/timing_serial.metal"));
        let raster = CString::new(if gs {
            include_str!(concat!(env!("OUT_DIR"), "/gs_draw.metal"))
        } else {
            serial
        })
        .ok()?;
        let parallel_draw =
            CString::new(include_str!(concat!(env!("OUT_DIR"), "/draw.metal"))).ok()?;
        let fill = CString::new(if gs {
            include_str!(concat!(env!("OUT_DIR"), "/gs_bin.metal"))
        } else {
            include_str!(concat!(env!("OUT_DIR"), "/fill.metal"))
        })
        .ok()?;
        let copy = CString::new(if gs {
            include_str!(concat!(env!("OUT_DIR"), "/gs_upload.metal"))
        } else {
            include_str!(concat!(env!("OUT_DIR"), "/copy.metal"))
        })
        .ok()?;
        #[cfg(feature = "geometry-timing")]
        let timing = [
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/geometry_bin.metal"
            )))
            .ok()?,
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/geometry_prefix.metal"
            )))
            .ok()?,
            CString::default(),
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/geometry_shade.metal"
            )))
            .ok()?,
        ];
        #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
        let timing = [
            CString::new(include_str!(concat!(env!("OUT_DIR"), "/timing_bin.metal"))).ok()?,
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/timing_prefix.metal"
            )))
            .ok()?,
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/timing_resolve.metal"
            )))
            .ok()?,
            CString::new(include_str!(concat!(
                env!("OUT_DIR"),
                "/timing_shade.metal"
            )))
            .ok()?,
        ];
        #[cfg(feature = "gpu-timing")]
        let sources = timing.each_ref().map(|s| s.as_ptr());
        #[cfg(feature = "geometry-timing")]
        let shuffle_prefix = concat!(
            include_str!(concat!(env!("OUT_DIR"), "/geometry_prefix_shuffle.metal")),
            "\0"
        )
        .as_ptr()
        .cast::<c_char>();
        #[cfg(not(feature = "geometry-timing"))]
        let shuffle_prefix = core::ptr::null();
        #[cfg(feature = "gpu-timing")]
        let (timing_ptr, scratch_bytes) = (sources.as_ptr(), crate::raster::SCRATCH_BYTES);
        #[cfg(not(feature = "gpu-timing"))]
        let (timing_ptr, scratch_bytes) = (core::ptr::null(), 0);
        Some(Self {
            gs,
            needs_vram: true,
            gs_submission: Default::default(),
            gs_work: [None; REGIONS],
            crtc: [0; 3],
            cache_live: false,
            encoding_failed: false,
            objects: NonNull::new(unsafe {
                ob_metal_create(
                    shader.as_ptr(),
                    if gs {
                        concat!(
                            include_str!(concat!(env!("OUT_DIR"), "/gs_scanout_pair.metal")),
                            "\0"
                        )
                    } else {
                        concat!(
                            include_str!(concat!(env!("OUT_DIR"), "/scanout_pair.metal")),
                            "\0"
                        )
                    }
                    .as_ptr()
                    .cast(),
                    raster.as_ptr(),
                    fill.as_ptr(),
                    copy.as_ptr(),
                    parallel_draw.as_ptr(),
                    size_of::<crate::raster::Batch>(),
                    crate::raster::DRAW_SLOTS as u32,
                    timing_ptr,
                    shuffle_prefix,
                    scratch_bytes,
                    if cfg!(feature = "geometry-timing") {
                        Batch::CACHE_END - Batch::CACHE_START
                    } else {
                        0
                    },
                    if gs { crate::gs::GS_BUFFER_SIZE } else { 0 },
                    max_lanes,
                )
            })?,
            presenter,
            staged_ns: 0,
            queued_ns: 0,
            staged_sample: ScanSample::default(),
            samples: Default::default(),
            scans: [None; 2],
            field: 0,
            origins: [0; crate::raster::DRAW_SLOTS],
            scan_cursor: 0,
            stats: profile.then(DrawStats::default),
            pending: [None; crate::raster::DRAW_SLOTS],
            cursor: 0,
        })
    }

    pub fn available() -> bool {
        unsafe { ob_metal_available() }
    }

    /// A GS renderer with a frontend of its own that has no screen. It queues
    /// each presented picture for [`Self::take_picture`].
    pub fn new_headless_gs(profile: bool) -> Option<Self> {
        Self::new_headless_gs_with_lanes(profile, GS_DRAW_LANES)
    }

    /// [`Self::new_headless_gs`] with a workgroup limit, to run the kernel
    /// at the size that smaller devices use.
    pub fn new_headless_gs_with_lanes(profile: bool, max_lanes: u32) -> Option<Self> {
        let presenter = Presenter::Queued(ob_metal_headless_submit);
        unsafe { Self::create(presenter, profile, true, max_lanes) }
    }

    /// Sum the device time of GS command buffers from now on.
    pub fn enable_gs_timing(&mut self) {
        unsafe { ob_metal_gs_timing(self.objects.as_ptr(), true) }
    }

    /// GS device nanoseconds and completed command buffers since the
    /// previous call, after [`Self::enable_gs_timing`].
    pub fn take_gs_time(&mut self) -> (u64, u64) {
        let mut out = [0u64; 2];
        unsafe { ob_metal_take_gs_time(self.objects.as_ptr(), out.as_mut_ptr()) };
        (out[0], out[1])
    }

    /// The device's copy of local memory once it is idle.
    pub fn gs_vram(&mut self) -> &[u8] {
        assert!(self.gs);
        self.wait_gs();
        unsafe { core::slice::from_raw_parts(ob_metal_gs_vram(self.objects.as_ptr()), 4 << 20) }
    }

    /// Wait for every picture on the device.
    pub fn finish(&mut self) {
        self.drain_scans();
    }

    /// Wait for the oldest picture that a renderer without a screen has
    /// presented, and return its number of pixels. The renderer draws at
    /// most two at a time, but keeps every picture until this call.
    pub fn take_picture(&mut self, pixels: &mut [u32]) -> Option<usize> {
        let count = unsafe {
            let queue = ob_metal_queue(self.objects.as_ptr());
            ob_metal_headless_take(queue, pixels.as_mut_ptr(), pixels.len())
        };
        (count != 0).then_some(count)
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

    /// Start the work of a field, which [`Self::present`] then shows.
    pub fn stage_gs(&mut self, gs: &mut crate::gs::Reference) -> bool {
        if !self.gs {
            return false;
        }
        let resident = gs.has_backend();
        let (vram, dirty, gpu_unmirrored, batch, crtc) = gs.vram_and_state_mut();
        if !self.submit_gs(vram, dirty, batch) {
            return false;
        }
        if resident {
            batch.mark(gpu_unmirrored);
            batch.clear();
        }
        // A V1 frontend draws on a queue of its own, unordered with ours.
        if matches!(self.presenter, Presenter::Synchronous(_)) && !self.wait_gs() {
            return false;
        }
        self.crtc = crtc;
        self.field += 1;
        true
    }

    /// Start whatever the device does not have yet, without waiting for it.
    /// The batch stays, so that the CPU can still replay it.
    fn submit_gs(
        &mut self,
        vram: &[u8],
        dirty: &mut [u64; 8],
        batch: &mut crate::gs::Batch,
    ) -> bool {
        if self.encoding_failed {
            return false;
        }
        let full = self.needs_vram;
        if !self.gs_submission.is_due(dirty, batch, full) {
            return true;
        }
        let region = self.gs_submission.region();
        if !self.wait_gs_region(region) {
            return false;
        }
        let objects = self.objects.as_ptr();
        let buffer = unsafe { ob_metal_gs_vram(objects) }.cast_mut();
        self.gs_submission
            .stage_parts(vram, dirty, batch, full, |offset, src| {
                assert!(offset + src.len() <= crate::gs::GS_BUFFER_SIZE);
                // SAFETY: Shared storage. The device has finished with this
                // region, and never writes to one.
                unsafe {
                    core::ptr::copy_nonoverlapping(src.as_ptr(), buffer.add(offset), src.len())
                }
            });
        let (copies, passes) = self.gs_submission.work();
        let command = unsafe {
            ob_metal_submit_gs(
                objects,
                copies.as_ptr(),
                copies.len(),
                passes.as_ptr(),
                passes.len(),
            )
        };
        self.gs_work[region] = NonNull::new(command);
        self.encoding_failed = command.is_null();
        if self.encoding_failed {
            return false;
        }
        self.gs_submission.commit();
        self.needs_vram = false;
        true
    }

    /// Wait until the device has finished with a region. Its passes failed if
    /// this returns false.
    fn wait_gs_region(&mut self, region: usize) -> bool {
        let Some(command) = self.gs_work[region].take() else {
            return true;
        };
        let none = core::ptr::null_mut();
        // SAFETY: The command buffer is committed, and this releases it.
        let ok = unsafe { ob_metal_wait(command.as_ptr(), false, none, core::ptr::null_mut()) };
        self.encoding_failed |= !ok;
        ok
    }

    /// Wait for all passes on the device.
    fn wait_gs(&mut self) -> bool {
        let mut ok = true;
        for region in 0..REGIONS {
            ok &= self.wait_gs_region(region);
        }
        ok
    }

    pub fn stage(&mut self, vram: &[u16], uploads: &mut Batch) -> bool {
        if !self.stage_uploads(vram, uploads) {
            return false;
        }
        self.field += 1;
        if self.stats.is_some() {
            self.staged_ns = unsafe { ob_metal_now() };
            self.staged_sample = ScanSample {
                draw: NonNull::new(unsafe { ob_metal_take_draw(self.objects.as_ptr()) }),
                encoded: 0,
            };
        }
        // Submit only after the final queued VRAM edit. V1 may render on
        // an unrelated queue and always drains through its existing path.
        if matches!(self.presenter, Presenter::Queued(_)) {
            self.queue();
        }
        true
    }

    fn stage_uploads(&mut self, vram: &[u16], uploads: &mut Batch) -> bool {
        if self.gs {
            return false;
        }
        if self.encoding_failed {
            return false;
        }
        assert_eq!(vram.len(), 1024 * 512);
        if !uploads.has_upload() {
            return true;
        }
        let bytes = if self.can_queue_upload(uploads) {
            // A pending writer is already tracked by the core. The same
            // resolve will retire the edit, including a standalone stage.
            let slot = self.cursor;
            if !self.wait_slot(slot, DrawWait::Current) {
                return false;
            }
            self.origins[slot] = self.field;
            let (upload, bytes) = MetalUpload::prepare(vram, uploads);
            self.pending[slot] = NonNull::new(unsafe {
                ob_metal_upload(self.objects.as_ptr(), slot as u32, &upload)
            });
            if self.pending[slot].is_none() {
                self.encoding_failed = true;
                return false;
            }
            self.cursor = (slot + 1) % self.pending.len();
            if let Some(stats) = &mut self.stats {
                stats.queued_uploads += 1;
                stats.queued_upload_bytes += bytes as u64;
            }
            bytes
        } else {
            if !self.drain_slots(DrawWait::Upload) {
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
        let mut times = [0; 2];
        let start = self.stats.as_ref().map(|_| std::time::Instant::now());
        // Only successful V2 submissions enter this ring. Waiting also
        // releases the +1 command reference returned by ob_metal_encode.
        let ok = unsafe {
            ob_metal_wait(
                command.as_ptr(),
                false,
                if start.is_some() {
                    &raw mut times
                } else {
                    core::ptr::null_mut()
                },
                core::ptr::null_mut(),
            )
        };
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.scanout_wait_host_ns += start.elapsed().as_nanos() as u64;
            self.samples[slot].finish(stats, times);
            if times[1] > times[0] {
                stats.scanout_ns += times[1] - times[0];
                stats.timed_scanouts += 1;
            }
        }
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

    fn queue(&mut self) -> *mut c_void {
        let start = self.stats.as_ref().map(|_| unsafe { ob_metal_now() });
        let queue = unsafe { ob_metal_queue(self.objects.as_ptr()) };
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            self.queued_ns = unsafe { ob_metal_now() };
            stats.queue_call_ns += self.queued_ns - start;
            stats.stage_to_queue_ns += self.queued_ns.saturating_sub(self.staged_ns);
        }
        queue
    }

    pub fn present(&mut self, width: u32, height: u32, display: [u32; 4]) -> bool {
        if self.encoding_failed {
            return false;
        }
        // Only a V2 submit commits on our exact command queue before
        // returning. A V1 callback may encode on an unrelated queue.
        let queued = matches!(self.presenter, Presenter::Queued(_));
        if !queued && self.pending.iter().any(Option::is_some) {
            return false;
        }
        struct Frame {
            objects: NonNull<c_void>,
            display: [u32; 12],
            timing_command: *mut *mut c_void,
            encoded: Option<u64>,
        }
        unsafe extern "C" fn encode(
            context: *mut c_void,
            command: *mut c_void,
            target: *mut c_void,
        ) -> bool {
            let frame = unsafe { &mut *context.cast::<Frame>() };
            let ok = unsafe {
                ob_metal_encode(
                    frame.objects.as_ptr(),
                    frame.display.as_ptr(),
                    command,
                    target,
                    frame.timing_command,
                )
            };
            if ok && frame.encoded.is_some() {
                frame.encoded = Some(unsafe { ob_metal_now() });
            }
            ok
        }
        if queued && !self.retire_scan(self.scan_cursor) {
            return false;
        }
        let mut command = core::ptr::null_mut();
        let mut frame = Frame {
            objects: self.objects,
            display: crate::gs::scanout_constants(display, self.crtc, self.gs),
            encoded: (queued && self.stats.is_some()).then_some(0),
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
            if let (Some(encoded), Some(stats)) = (frame.encoded, &mut self.stats) {
                stats.queue_to_encode_ns += encoded.saturating_sub(self.queued_ns);
                self.staged_sample.encoded = encoded;
                self.samples[self.scan_cursor] = core::mem::take(&mut self.staged_sample);
            }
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
        self.wait_gs();
        for cb in self.pending.iter_mut().filter_map(Option::take) {
            unsafe {
                // A failed encoder can leave a partial blit in the open
                // group. Release all its slot references without submitting.
                ob_metal_wait(
                    cb.as_ptr(),
                    !self.encoding_failed,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                );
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
        if self.gs {
            return None;
        }
        if self.encoding_failed || vram.len() != 1024 * 512 {
            return None;
        }
        let start = self.stats.as_ref().map(DrawStats::begin_enqueue);
        let written = batch.written()?;
        let passes = batch.timing_groups();
        let parts = batch.uploads();
        let slot = self.cursor;
        self.cursor = (slot + 1) % self.pending.len();
        let seed = cfg!(feature = "geometry-timing") && (!self.cache_live || batch.seed_cache);
        let queue_upload = !seed && self.can_queue_upload(batch);
        if (seed || (batch.has_upload() && !queue_upload)) && !self.drain_slots(DrawWait::Upload) {
            return None;
        }
        if !self.wait_slot(slot, DrawWait::Current) {
            return None;
        }
        let (edit, uploaded) = if queue_upload {
            let (upload, bytes) = MetalUpload::prepare(vram, batch);
            (Some(upload), bytes)
        } else {
            (None, self.upload_vram(vram, batch))
        };
        self.origins[slot] = self.field;
        let mut copied = 0;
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
                if start.is_some() {
                    &raw mut copied
                } else {
                    core::ptr::null_mut()
                },
            )
        });
        if self.pending[slot].is_none() {
            self.encoding_failed = true;
            return None;
        }
        self.cache_live = true;
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.end_enqueue(start);
            stats.batch_copy_ns += copied;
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
    #[cfg(feature = "geometry-timing")]
    fn snapshot_cache(&mut self, batch: &mut crate::raster::Batch) -> bool {
        if self.encoding_failed || self.pending.iter().any(Option::is_some) {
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

    fn read_tiles(
        &mut self,
        vram: &mut [u16],
        tiles: &crate::raster::VramTiles,
        edits: &Batch,
    ) -> bool {
        if self.encoding_failed
            || self.pending.iter().any(Option::is_some)
            || vram.len() != 1024 * 512
        {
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
        tiles.copy_pixels(pixels, vram, edits, self.stats.as_mut());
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
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn enqueue_timing(
        &mut self,
        source: &[u16],
        batch: &mut crate::raster::Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.enqueue_batch(source, batch)
    }

    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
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

impl crate::gs::GsBackend for Scanout {
    fn residency(&self) -> crate::gs::GsResidency {
        crate::gs::GsResidency::OnContextDestroy
    }

    fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut crate::gs::Batch,
        need_pages: [u64; 8],
    ) -> bool {
        if !self.gs || !self.submit_gs(vram, dirty, batch) {
            return false;
        }
        batch.mark(gpu_unmirrored);
        let mut pages = gpu_unmirrored.iter().zip(&need_pages);
        if pages.any(|(unmirrored, need)| unmirrored & need != 0) {
            if !self.wait_gs() {
                return false;
            }
            crate::gs::copy_dirty_pages(self.gs_vram(), vram, gpu_unmirrored, need_pages);
        }
        batch.clear();
        true
    }
}

impl Scanout {
    fn drain_slots(&mut self, reason: DrawWait) -> bool {
        !self.encoding_failed
            && (0..self.pending.len())
                .all(|i| self.wait_slot((self.cursor + i) % self.pending.len(), reason))
    }
    fn wait_slot(&mut self, slot: usize, reason: DrawWait) -> bool {
        let Some(cb) = self.pending[slot].take() else {
            return true;
        };
        let mut times = [0; 2];
        let out = if self.stats.is_some() {
            &raw mut times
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
        if !unsafe { ob_metal_wait(cb.as_ptr(), true, out, pending) } {
            return false;
        }
        // Each slot retained one reference. Retire the group together and
        // count its GPU interval only once.
        for borrower in &mut self.pending {
            if *borrower == Some(cb) {
                *borrower = None;
                unsafe {
                    ob_metal_finished_duration(cb.as_ptr());
                }
            }
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.record_wait(
                start.elapsed().as_nanos() as u64,
                sampled.then_some(unfinished),
                reason,
                self.field - self.origins[slot],
            );
        }
        if times[1] > times[0]
            && let Some(stats) = &mut self.stats
        {
            stats.draw_ns += times[1] - times[0];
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
        if !self.drain_slots(DrawWait::Readback) {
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

#[cfg(all(test, feature = "geometry-timing"))]
#[test]
fn invalid_blit_never_publishes_a_prefix_or_commits_an_abandoned_group() {
    unsafe extern "C" fn unused(
        _: u32,
        _: u32,
        _: *mut c_void,
        _: obelisk_abi::retropal_metal::Encode,
        _: *mut c_void,
    ) -> bool {
        false
    }
    // Use real Metal buffers without a presentation callback.
    if cfg!(target_os = "macos") && !Scanout::available() {
        return;
    }
    let scanout = unsafe { Scanout::new(Presenter::Queued(unused), false) }.unwrap();
    let objects = scanout.objects.as_ptr();
    let cpu = [0x5432u16; 32];
    let mut upload = MetalUpload {
        source: cpu.as_ptr(),
        count: 1,
        regions: [[0; 3]; Batch::MAX_UPLOAD_RUNS],
    };
    let mut mirror = [0u16; 32];
    unsafe {
        ob_metal_stage(objects, mirror.as_ptr(), 0, size_of_val(&mirror));
        upload.regions[0] = [0, 0, 32];
        let cb = ob_metal_upload(objects, 0, &upload);
        assert!(!cb.is_null());
        upload.count = 2;
        upload.regions[0] = [0, 32, 32];
        upload.regions[1] = [size_of::<Batch>() as u32, 0, 32];
        assert!(ob_metal_upload(objects, 1, &upload).is_null());
        // Even deliberately committing the preceding command must copy
        // only its own bytes. The next group's abort must never submit.
        assert!(ob_metal_wait(
            cb,
            true,
            core::ptr::null_mut(),
            core::ptr::null_mut()
        ));
        let pixels = ob_metal_readback(objects, core::ptr::null_mut(), 0, [0, 0].as_ptr(), false);
        core::ptr::copy_nonoverlapping(pixels, mirror.as_mut_ptr(), mirror.len());
        assert_eq!(mirror[..16], cpu[..16]);
        assert_eq!(mirror[16..], [0; 16]);
        upload.count = 1;
        let abandoned = ob_metal_upload(objects, 1, &upload);
        assert!(!abandoned.is_null());
        assert!(!ob_metal_wait(
            abandoned,
            false,
            core::ptr::null_mut(),
            core::ptr::null_mut()
        ));
    }
}
