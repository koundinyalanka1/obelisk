//! Libretro creates the context after load on some frontends, and synchronously
//! inside SET_HW_RENDER on others. Both callbacks refer to the current session.
use core::ptr;
use gpu_hal::{
    raster::{Batch, Rasterizer},
    vulkan::Renderer,
};
use obelisk_abi::raw::{EnvironmentFn, VideoRefresh};
use obelisk_abi::vulkan::{
    CONTEXT_VULKAN, GET_HW_RENDER_INTERFACE, HW_FRAME_BUFFER_VALID, HwRenderCallback,
    InterfaceHeader, SET_HW_RENDER, VulkanInterface, vk,
};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

type Shared = Arc<Mutex<Context>>;
static CURRENT: Mutex<Weak<Mutex<Context>>> = Mutex::new(Weak::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Active {
    api: VulkanInterface,
    renderer: Renderer,
}
// The callbacks and handles belong to a serialized Libretro context.
unsafe impl Send for Active {}

pub(super) struct Context {
    env: EnvironmentFn,
    profile: bool,
    gs: bool,
    generation: u64,
    controlled_destroy: bool,
    checkpoint_failed: bool,
    active: Option<Active>,
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            unsafe {
                active.renderer.retire();
            }
        }
    }
}

pub(super) fn request(env: EnvironmentFn, profile: bool, gs: bool) -> Option<Shared> {
    let epoch = crate::runtime().epoch;
    // Opt in only when the frontend guarantees a live destroy callback before
    // replacing a device in a continuing session. Other v5 hosts may lose it.
    let mut version = 0u32;
    let controlled_destroy = (cfg!(feature = "geometry-timing") || gs)
        && unsafe {
            env(
                obelisk_abi::vulkan::GET_CONTROLLED_DESTROY,
                (&raw mut version).cast(),
            )
        }
        && version == 1;
    if !super::playstation::probing(epoch) {
        return None;
    }
    let session = Arc::new(Mutex::new(Context {
        env,
        profile,
        gs,
        generation: 0,
        controlled_destroy,
        checkpoint_failed: false,
        active: None,
    }));
    *lock(&CURRENT) = Arc::downgrade(&session);
    let mut hw = HwRenderCallback {
        context_type: CONTEXT_VULKAN,
        context_reset: Some(reset),
        context_destroy: Some(destroy),
        ..Default::default()
    };
    if !unsafe { env(SET_HW_RENDER, (&raw mut hw).cast()) } {
        return None;
    }
    if !super::playstation::probing(epoch) {
        return None;
    }
    unsafe {
        env(
            obelisk_abi::vulkan::SET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE,
            ptr::from_ref(&super::vulkan_context::V1).cast_mut().cast(),
        );
    }
    let usable = {
        let ctx = lock(&session);
        ctx.generation == 0 || ctx.active.is_some()
    };
    usable.then_some(session)
}

unsafe extern "C" fn reset() {
    let Some(session) = lock(&CURRENT).upgrade() else {
        return;
    };
    let (env, generation) = {
        let mut ctx = lock(&session);
        // No destroy callback means the previous device may already be gone.
        if ctx.controlled_destroy && ctx.active.is_some() {
            ctx.checkpoint_failed = true;
        }
        ctx.active = None;
        ctx.generation = ctx.generation.wrapping_add(1);
        if ctx.checkpoint_failed {
            let env = ctx.env;
            drop(ctx);
            super::playstation::message(
                env,
                c"Obelisk lost the Vulkan device before VRAM could be saved. Reload the session.",
            );
            return;
        }
        (ctx.env, ctx.generation)
    };
    let mut base: *const InterfaceHeader = ptr::null();
    let provided = unsafe { env(GET_HW_RENDER_INTERFACE, (&raw mut base).cast()) };
    let mut ctx = lock(&session);
    if ctx.generation != generation {
        return;
    }
    if provided
        && let Some(api) = unsafe { VulkanInterface::from_header(base) }
        && let Ok(mut renderer) = unsafe { Renderer::for_console(api, ctx.profile, ctx.gs) }
    {
        renderer.set_gs_controlled(ctx.controlled_destroy);
        ctx.active = Some(Active { api, renderer });
        return;
    }
    drop(ctx);
    super::playstation::message(env, c"Obelisk could not initialize the Vulkan interface.");
}

unsafe extern "C" fn destroy() {
    let Some(session) = lock(&CURRENT).upgrade() else {
        return;
    };
    let controlled = lock(&session).controlled_destroy;
    let detach = |valid: bool| {
        let mut ctx = lock(&session);
        ctx.checkpoint_failed |= !valid;
        ctx.generation = ctx.generation.wrapping_add(1);
        ctx.active.take()
    };
    let owner = crate::runtime().session.clone();
    let active = if controlled && let Some(owner) = owner {
        owner.before_vulkan_destroy(&session, detach)
    } else {
        detach(true)
    };
    if let Some(active) = active {
        unsafe {
            active.renderer.retire();
        }
    }
}

impl Context {
    pub(super) fn take_stats(&mut self) -> gpu_hal::raster::DrawStats {
        self.active
            .as_mut()
            .map(|a| a.renderer.take_stats())
            .unwrap_or_default()
    }

    pub(super) fn ready(&self) -> bool {
        self.active.is_some()
    }
    pub(super) fn stage_gs(&mut self, gs: &mut gpu_hal::gs::Reference) -> Option<u64> {
        self.active.as_mut()?.renderer.stage_gs(gs).ok()?;
        Some(self.generation)
    }
    pub(super) fn stage(&mut self, vram: &[u16], uploads: &mut Batch) -> Option<u64> {
        self.active.as_mut()?.renderer.stage(vram, uploads).ok()?;
        Some(self.generation)
    }
}

impl Rasterizer for Context {
    fn snapshot_cache(&mut self, batch: &mut Batch) -> bool {
        // The last pre-callback snapshot is still valid before the new device's first draw.
        self.active
            .as_mut()
            .is_none_or(|a| a.renderer.snapshot_cache(batch))
    }

    fn vram_visibility(&self) -> gpu_hal::raster::VramVisibility {
        if self.controlled_destroy && gpu_hal::raster::RESIDENT_VRAM {
            gpu_hal::raster::VramVisibility::OnContextDestroy
        } else if gpu_hal::raster::RESIDENT_VRAM {
            gpu_hal::raster::VramVisibility::BeforeFrontend
        } else {
            gpu_hal::raster::VramVisibility::Immediate
        }
    }
    fn read_tiles(
        &mut self,
        vram: &mut [u16],
        tiles: &gpu_hal::raster::VramTiles,
        edits: &Batch,
    ) -> bool {
        self.active
            .as_mut()
            .is_some_and(|a| a.renderer.read_tiles(vram, tiles, edits))
    }

    #[cfg(feature = "gpu-timing")]
    fn supports_texture_timing(&self) -> bool {
        true
    }

    fn uses_batch_cache(&self) -> bool {
        true
    }

    fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
        self.active
            .as_mut()
            .is_some_and(|a| a.renderer.execute(vram, batch))
    }
    fn enqueue(&mut self, vram: &mut [u16], batch: &mut Batch) -> Option<core::ops::Range<usize>> {
        self.active
            .as_mut()
            .and_then(|a| a.renderer.enqueue(vram, batch))
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn enqueue_timing(
        &mut self,
        source: &[u16],
        batch: &mut Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.active
            .as_mut()
            .and_then(|a| a.renderer.enqueue_timing(source, batch))
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn resolve_timing(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: &mut Batch,
    ) -> bool {
        self.active
            .as_mut()
            .is_some_and(|a| a.renderer.resolve_timing(vram, written, batch))
    }
    fn resolve(&mut self, vram: &mut [u16], written: core::ops::Range<usize>) -> bool {
        self.active
            .as_mut()
            .is_some_and(|a| a.renderer.resolve(vram, written))
    }
}

impl gpu_hal::gs::GsBackend for Context {
    fn residency(&self) -> gpu_hal::gs::GsResidency {
        if self.controlled_destroy {
            gpu_hal::gs::GsResidency::OnContextDestroy
        } else {
            gpu_hal::gs::GsResidency::BeforeFrontend
        }
    }

    fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut gpu_hal::gs::Batch,
        need_pages: [u64; 8],
    ) -> bool {
        self.active.as_mut().is_some_and(|a| {
            a.renderer
                .resolve_gs(vram, dirty, gpu_unmirrored, batch, need_pages)
                .is_ok()
        })
    }
}

pub(super) fn present(
    session: &Shared,
    generation: u64,
    size: [u32; 2],
    display: [u32; 4],
    video: VideoRefresh,
) {
    let api = {
        let ctx = lock(session);
        if ctx.generation != generation {
            return;
        }
        let Some(active) = &ctx.active else { return };
        active.api
    };
    let current = || lock(session).generation == generation;
    let mask = unsafe { api.get_sync_index_mask.unwrap()(api.handle) };
    if !current() {
        return;
    }
    let index = unsafe { api.get_sync_index.unwrap()(api.handle) };
    if !current() {
        return;
    }
    unsafe { api.wait_sync_index.unwrap()(api.handle) };
    let image = {
        let mut ctx = lock(session);
        if ctx.generation != generation {
            return;
        }
        let Some(active) = &mut ctx.active else {
            return;
        };
        let Ok(image) = active.renderer.frame(index, mask, size, display) else {
            return;
        };
        image
    };
    unsafe {
        api.set_image.unwrap()(api.handle, &image, 0, ptr::null(), vk::QUEUE_FAMILY_IGNORED);
    }
    if current()
        && let Some(video) = video
    {
        unsafe {
            video(HW_FRAME_BUFFER_VALID, size[0], size[1], 0);
        }
    }
}
