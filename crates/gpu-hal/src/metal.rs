use core::{
    ffi::{c_char, c_void},
    ptr::NonNull,
};
use obelisk_abi::retropal_metal::Render;
use std::ffi::CString;

unsafe extern "C" {
    fn ob_metal_create(
        source: *const c_char,
        raster: *const c_char,
        fill: *const c_char,
        parallel_draw: *const c_char,
        batch_bytes: usize,
    ) -> *mut c_void;
    fn ob_metal_destroy(objects: *mut c_void);
    fn ob_metal_draw(
        objects: *mut c_void,
        vram: *mut u16,
        batch: *mut crate::raster::Batch,
        bytes: usize,
        ranges: *const usize,
        fill_rows: u32,
        draw_groups: u32,
    ) -> bool;
    fn ob_metal_stage(objects: *mut c_void, vram: *const u16);
    fn ob_metal_encode(
        objects: *mut c_void,
        display: *const u32,
        command: *mut c_void,
        target: *mut c_void,
    ) -> bool;
}

pub struct Scanout {
    objects: NonNull<c_void>,
    render: Render,
}

// Metal objects can move between threads. Staging and submission both require
// exclusive access to the renderer, and submission completes synchronously.
unsafe impl Send for Scanout {}

impl Scanout {
    /// # Safety
    /// The frontend must implement the synchronous RetroPal Metal v1 contract.
    pub unsafe fn new(render: Render) -> Option<Self> {
        let shader = CString::new(concat!(
            include_str!("metal/fullscreen.metal"),
            "\n",
            include_str!("metal/scanout.metal")
        ))
        .ok()?;
        let raster = CString::new(include_str!("metal/raster.metal")).ok()?;
        let parallel_draw = CString::new(include_str!("metal/draw.metal")).ok()?;
        let fill = CString::new(include_str!("metal/fill.metal")).ok()?;
        Some(Self {
            objects: NonNull::new(unsafe {
                ob_metal_create(
                    shader.as_ptr(),
                    raster.as_ptr(),
                    fill.as_ptr(),
                    parallel_draw.as_ptr(),
                    size_of::<crate::raster::Batch>(),
                )
            })?,
            render,
        })
    }

    pub fn stage(&mut self, vram: &[u16]) {
        assert_eq!(vram.len(), 1024 * 512);
        unsafe { ob_metal_stage(self.objects.as_ptr(), vram.as_ptr()) }
    }

    pub fn present(&mut self, width: u32, height: u32, display: [u32; 4]) -> bool {
        struct Frame {
            objects: NonNull<c_void>,
            display: [u32; 4],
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
                )
            }
        }
        let mut frame = Frame {
            objects: self.objects,
            display,
        };
        unsafe { (self.render)(width, height, encode, (&raw mut frame).cast()) }
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        unsafe { ob_metal_destroy(self.objects.as_ptr()) }
    }
}

impl crate::raster::Rasterizer for Scanout {
    fn uses_batch_cache(&self) -> bool {
        true
    }

    fn execute(&mut self, vram: &mut [u16], batch: &mut crate::raster::Batch) -> bool {
        let Some(written) = batch.written() else {
            return false;
        };
        let upload = batch.take_upload();
        let ranges = [
            upload.start * 2,
            upload.len() * 2,
            written.start * 2,
            written.len() * 2,
        ];
        if vram.len() != 1024 * 512 {
            return false;
        }
        unsafe {
            ob_metal_draw(
                self.objects.as_ptr(),
                vram.as_mut_ptr(),
                batch,
                batch.byte_len(),
                ranges.as_ptr(),
                batch.parallel_fill_rows(),
                batch.draw_groups,
            )
        }
    }
}
