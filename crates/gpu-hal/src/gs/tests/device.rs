//! The GS devices that tests compare with the CPU rasterizer: Metal, and
//! every Vulkan device behind the loader that `OBELISK_VULKAN_LIBRARY` names.
//! The loader's own variables choose the drivers and layers.
use super::super::{GsBackend, Reference};
use std::sync::{Arc, Mutex};

/// The calls that a frontend's fields make.
pub(super) trait Device: GsBackend {
    fn stage(&mut self, gs: &mut Reference) -> bool;
    /// Start the scanout of the staged field.
    fn present(&mut self, size: [u32; 2], display: [u32; 4]) -> bool;
    /// Wait for the oldest unread picture, as XRGB8888. At most two may be
    /// unread at a time.
    fn picture(&mut self) -> Vec<u32>;
    /// The device's copy of local memory once it is idle.
    fn memory(&mut self) -> &[u8];
}

pub(super) type Shared = Arc<Mutex<dyn Device>>;
/// A device counts the commands of one machine, so each machine of a test
/// makes its own.
pub(super) type Make = Box<dyn Fn() -> Shared>;

/// Each device, with all lanes of the draw kernel and with 64 of them.
pub(super) fn devices() -> Vec<(String, Make)> {
    #[allow(unused_mut)]
    let mut found: Vec<(String, Make)> = Vec::new();
    #[cfg(any(target_os = "ios", all(target_os = "macos", feature = "reference")))]
    metal::devices(&mut found);
    #[cfg(all(feature = "vulkan", unix))]
    if let Some(library) = std::env::var_os("OBELISK_VULKAN_LIBRARY") {
        vulkan::devices(&library, &mut found);
    }
    found
}

#[cfg(any(target_os = "ios", all(target_os = "macos", feature = "reference")))]
mod metal {
    use super::*;
    use crate::gs::{Batch, GS_DRAW_LANES, GsResidency};
    use crate::metal::{
        Presenter, Scanout, ob_metal_headless_queue, ob_metal_headless_submit,
        ob_metal_headless_take,
    };
    use core::{cell::Cell, ffi::c_void};
    use obelisk_abi::retropal_metal::Encode;
    use std::collections::VecDeque;

    pub(super) fn devices(found: &mut Vec<(String, Make)>) {
        if cfg!(target_os = "macos") && !Scanout::available() {
            return;
        }
        // The frontend of the second device knows only V1 of the interface.
        found.push((
            format!("Metal, {GS_DRAW_LANES} lanes"),
            Box::new(|| Arc::new(Mutex::new(Scanout::new_headless_gs(false).unwrap()))),
        ));
        found.push((
            "Metal, 64 lanes".into(),
            Box::new(|| {
                let presenter = Presenter::Synchronous(render);
                let metal = unsafe { Scanout::create(presenter, false, true, 64) };
                Arc::new(Mutex::new(Synchronous {
                    metal: metal.unwrap(),
                    shown: VecDeque::new(),
                }))
            }),
        ));
    }

    impl Device for Scanout {
        fn stage(&mut self, gs: &mut Reference) -> bool {
            self.stage_gs(gs)
        }

        fn present(&mut self, [width, height]: [u32; 2], display: [u32; 4]) -> bool {
            self.present(width, height, display)
        }

        fn picture(&mut self) -> Vec<u32> {
            let mut pixels = vec![0; 1280 * 1024];
            let count = self.take_picture(&mut pixels).unwrap();
            pixels.truncate(count);
            pixels
        }

        fn memory(&mut self) -> &[u8] {
            self.gs_vram()
        }
    }

    thread_local! {
        /// The picture that [`render`] has just shown.
        static PICTURE: Cell<Vec<u32>> = const { Cell::new(Vec::new()) };
    }

    /// Draw on a queue that the renderer does not know, and return once the
    /// picture is complete.
    unsafe extern "C" fn render(
        width: u32,
        height: u32,
        encode: Encode,
        context: *mut c_void,
    ) -> bool {
        static QUEUE: Mutex<usize> = Mutex::new(0);
        let mut queue = QUEUE.lock().unwrap();
        let mut pixels = vec![0; (width * height) as usize];
        let shown = unsafe {
            if *queue == 0 {
                *queue = ob_metal_headless_queue() as usize;
            }
            let queue = *queue as *mut c_void;
            ob_metal_headless_submit(width, height, queue, encode, context)
                && ob_metal_headless_take(queue, pixels.as_mut_ptr(), pixels.len()) != 0
        };
        PICTURE.set(pixels);
        shown
    }

    struct Synchronous {
        metal: Scanout,
        shown: VecDeque<Vec<u32>>,
    }

    impl GsBackend for Synchronous {
        fn residency(&self) -> GsResidency {
            self.metal.residency()
        }

        fn resolve_gs(
            &mut self,
            vram: &mut [u8],
            dirty: &mut [u64; 8],
            gpu_unmirrored: &mut [u64; 8],
            batch: &mut Batch,
            need_pages: [u64; 8],
        ) -> bool {
            self.metal
                .resolve_gs(vram, dirty, gpu_unmirrored, batch, need_pages)
        }
    }

    impl Device for Synchronous {
        fn stage(&mut self, gs: &mut Reference) -> bool {
            self.metal.stage_gs(gs)
        }

        fn present(&mut self, [width, height]: [u32; 2], display: [u32; 4]) -> bool {
            let shown = self.metal.present(width, height, display);
            self.shown.push_back(PICTURE.take());
            shown
        }

        fn picture(&mut self) -> Vec<u32> {
            self.shown.pop_front().unwrap()
        }

        fn memory(&mut self) -> &[u8] {
            self.metal.gs_vram()
        }
    }
}

#[cfg(all(feature = "vulkan", unix))]
mod vulkan {
    use super::*;
    use crate::gs::{Batch, GS_DRAW_LANES, GsResidency};
    use crate::vulkan::Renderer;
    use ash::{ext, khr, prelude::VkResult, vk};
    use core::ffi::{CStr, c_char, c_int, c_void};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use obelisk_abi::vulkan::{
        INTERFACE_VULKAN, VULKAN_INTERFACE_VERSION, VulkanImage, VulkanInterface,
    };
    use std::collections::VecDeque;
    use std::ffi::{CString, OsStr};
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn dlopen(name: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// Errors that a validation layer reported.
    static ERRORS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn report(
        severity: vk::DebugUtilsMessageSeverityFlagsEXT,
        _: vk::DebugUtilsMessageTypeFlagsEXT,
        data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
        _: *mut c_void,
    ) -> vk::Bool32 {
        let error = severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR);
        let text = unsafe { (*data).message_as_c_str() }.unwrap_or_default();
        let kind = if error { "error" } else { "warning" };
        eprintln!("Vulkan {kind}: {}", text.to_string_lossy());
        ERRORS.fetch_add(error.into(), Ordering::Relaxed);
        vk::FALSE
    }

    unsafe extern "C" fn set_image(
        _: *mut c_void,
        _: *const VulkanImage,
        _: u32,
        _: *const vk::Semaphore,
        _: u32,
    ) {
    }
    unsafe extern "C" fn sync_index(_: *mut c_void) -> u32 {
        0
    }
    unsafe extern "C" fn sync_mask(_: *mut c_void) -> u32 {
        1
    }
    unsafe extern "C" fn unused(_: *mut c_void) {}

    struct Host {
        entry: ash::Entry,
        instance: ash::Instance,
        messenger: Option<(ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            unsafe {
                if let Some((debug, messenger)) = &self.messenger {
                    debug.destroy_debug_utils_messenger(*messenger, None);
                }
                self.instance.destroy_instance(None);
            }
            if !std::thread::panicking() {
                assert_eq!(ERRORS.load(Ordering::Relaxed), 0, "validation errors");
            }
        }
    }

    /// The renderer on a device of its own, as in a frontend.
    struct Gpu {
        renderer: Option<Renderer>,
        controlled: bool,
        /// Shown images that nobody has read.
        shown: VecDeque<(VulkanImage, [u32; 2])>,
        fields: u32,
        device: ash::Device,
        queue: vk::Queue,
        memory: vk::PhysicalDeviceMemoryProperties,
        pool: vk::CommandPool,
        _host: Arc<Host>,
    }

    impl Drop for Gpu {
        fn drop(&mut self) {
            unsafe {
                if let Some(renderer) = self.renderer.take() {
                    renderer.retire();
                }
                self.device.destroy_command_pool(self.pool, None);
                self.device.destroy_device(None);
            }
        }
    }

    pub(super) fn devices(library: &OsStr, found: &mut Vec<(String, Make)>) {
        let host = Arc::new(unsafe { open(library) }.unwrap());
        for gpu in unsafe { host.instance.enumerate_physical_devices() }.unwrap() {
            let properties = unsafe { host.instance.get_physical_device_properties(gpu) };
            let name = properties.device_name_as_c_str().unwrap().to_string_lossy();
            // A frontend either announces that it destroys a context or not.
            // The second device also reads back through a buffer.
            for (lanes, controlled) in [(GS_DRAW_LANES, true), (64, false)] {
                let host = Arc::clone(&host);
                let make = move || -> Shared {
                    let device = unsafe { create(&host, gpu, lanes, controlled) };
                    Arc::new(Mutex::new(device.unwrap()))
                };
                found.push((format!("{name}, {lanes} lanes"), Box::new(make)));
            }
        }
    }

    unsafe fn open(library: &OsStr) -> VkResult<Host> {
        let path = CString::new(library.as_bytes()).unwrap();
        unsafe {
            let library = dlopen(path.as_ptr(), 2); // RTLD_NOW
            assert!(!library.is_null(), "cannot load {path:?}");
            let get = dlsym(library, c"vkGetInstanceProcAddr".as_ptr());
            assert!(!get.is_null(), "{path:?} is no Vulkan library");
            let entry = ash::Entry::from_static_fn(ash::StaticFn {
                get_instance_proc_addr: core::mem::transmute::<
                    *mut c_void,
                    vk::PFN_vkGetInstanceProcAddr,
                >(get),
            });
            let available = entry.enumerate_instance_extension_properties(None)?;
            let has = |name: &CStr| {
                let mut names = available.iter().map(|e| e.extension_name_as_c_str());
                names.any(|other| other == Ok(name))
            };
            let mut names = Vec::new();
            let mut flags = vk::InstanceCreateFlags::empty();
            if has(khr::portability_enumeration::NAME) {
                names.push(khr::portability_enumeration::NAME.as_ptr());
                flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
            }
            let debug = has(ext::debug_utils::NAME);
            if debug {
                names.push(ext::debug_utils::NAME.as_ptr());
            }
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let info = vk::InstanceCreateInfo::default()
                .flags(flags)
                .application_info(&app)
                .enabled_extension_names(&names);
            let instance = entry.create_instance(&info, None)?;
            let mut host = Host {
                entry,
                instance,
                messenger: None,
            };
            if debug {
                let debug = ext::debug_utils::Instance::new(&host.entry, &host.instance);
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(
                        vk::DebugUtilsMessageSeverityFlagsEXT::ERROR
                            | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING,
                    )
                    .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION)
                    .pfn_user_callback(Some(report));
                let messenger = debug.create_debug_utils_messenger(&info, None)?;
                host.messenger = Some((debug, messenger));
            }
            Ok(host)
        }
    }

    unsafe fn create(
        host: &Arc<Host>,
        gpu: vk::PhysicalDevice,
        lanes: u32,
        controlled: bool,
    ) -> VkResult<Gpu> {
        let instance = &host.instance;
        unsafe {
            let family = instance
                .get_physical_device_queue_family_properties(gpu)
                .iter()
                .position(|q| {
                    q.queue_flags
                        .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                })
                .unwrap() as u32;
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[1.0])];
            // A portability driver requires its extension to be enabled.
            let subset = khr::portability_subset::NAME;
            let names: Vec<_> = instance
                .enumerate_device_extension_properties(gpu)?
                .iter()
                .filter(|e| e.extension_name_as_c_str() == Ok(subset))
                .map(|_| subset.as_ptr())
                .collect();
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names);
            let device = instance.create_device(gpu, &info, None)?;
            let queue = device.get_device_queue(family, 0);
            let pool = device.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(family),
                None,
            )?;
            let mut result = Gpu {
                renderer: None,
                controlled,
                shown: VecDeque::new(),
                fields: 0,
                device,
                queue,
                memory: instance.get_physical_device_memory_properties(gpu),
                pool,
                _host: Arc::clone(host),
            };
            let api = VulkanInterface {
                interface_type: INTERFACE_VULKAN,
                interface_version: VULKAN_INTERFACE_VERSION,
                handle: core::ptr::null_mut(),
                instance: instance.handle(),
                gpu,
                device: result.device.handle(),
                get_device_proc_addr: Some(instance.fp_v1_0().get_device_proc_addr),
                get_instance_proc_addr: Some(host.entry.static_fn().get_instance_proc_addr),
                queue,
                queue_index: family,
                set_image: Some(set_image),
                get_sync_index: Some(sync_index),
                get_sync_index_mask: Some(sync_mask),
                set_command_buffers: None,
                wait_sync_index: Some(unused),
                lock_queue: Some(unused),
                unlock_queue: Some(unused),
                set_signal_semaphore: None,
            };
            let mut renderer = Renderer::with_lanes(api, false, true, lanes)?;
            renderer.set_gs_controlled(controlled);
            if !controlled {
                renderer.use_gs_readback()?;
            }
            result.renderer = Some(renderer);
            Ok(result)
        }
    }

    impl GsBackend for Gpu {
        fn residency(&self) -> GsResidency {
            if self.controlled {
                GsResidency::OnContextDestroy
            } else {
                GsResidency::BeforeFrontend
            }
        }

        fn resolve_gs(
            &mut self,
            vram: &mut [u8],
            dirty: &mut [u64; 8],
            gpu_unmirrored: &mut [u64; 8],
            batch: &mut Batch,
            need_pages: [u64; 8],
        ) -> bool {
            let renderer = self.renderer.as_mut().unwrap();
            let result = renderer.resolve_gs(vram, dirty, gpu_unmirrored, batch, need_pages);
            result.inspect_err(|error| eprintln!("{error}")).is_ok()
        }
    }

    impl Device for Gpu {
        fn stage(&mut self, gs: &mut Reference) -> bool {
            let result = self.renderer.as_mut().unwrap().stage_gs(gs);
            result.inspect_err(|error| eprintln!("{error}")).is_ok()
        }

        fn present(&mut self, size: [u32; 2], display: [u32; 4]) -> bool {
            // A frontend with two images shows them in turn.
            assert!(self.shown.len() < 2);
            let renderer = self.renderer.as_mut().unwrap();
            let image = renderer.frame(self.fields % 2, 3, size, display);
            self.fields += 1;
            self.shown
                .extend(image.as_ref().map(|&image| (image, size)));
            image.is_ok()
        }

        fn picture(&mut self) -> Vec<u32> {
            let (image, size) = self.shown.pop_front().unwrap();
            unsafe { self.read(&image, size) }.unwrap()
        }

        fn memory(&mut self) -> &[u8] {
            self.renderer.as_mut().unwrap().gs_vram()
        }
    }

    impl Gpu {
        /// Copy the shown image as a frontend samples it.
        unsafe fn read(
            &self,
            shown: &VulkanImage,
            [width, height]: [u32; 2],
        ) -> VkResult<Vec<u32>> {
            let d = &self.device;
            let bytes = u64::from(width) * u64::from(height) * 4;
            unsafe {
                let buffer = d.create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(bytes)
                        .usage(vk::BufferUsageFlags::TRANSFER_DST),
                    None,
                )?;
                let need = d.get_buffer_memory_requirements(buffer);
                let host =
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
                let kind = self
                    .memory
                    .memory_types_as_slice()
                    .iter()
                    .enumerate()
                    .position(|(i, ty)| {
                        need.memory_type_bits >> i & 1 != 0 && ty.property_flags.contains(host)
                    })
                    .unwrap();
                let memory = d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(need.size)
                        .memory_type_index(kind as u32),
                    None,
                )?;
                d.bind_buffer_memory(buffer, memory, 0)?;
                let cmd = d.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .command_buffer_count(1),
                )?;
                d.begin_command_buffer(cmd[0], &vk::CommandBufferBeginInfo::default())?;
                let source = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                d.cmd_pipeline_barrier(
                    cmd[0],
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[vk::ImageMemoryBarrier::default()
                        .image(shown.create_info.image)
                        .subresource_range(shown.create_info.subresource_range)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .old_layout(shown.image_layout)
                        .new_layout(source)
                        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
                );
                let region = vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    });
                d.cmd_copy_image_to_buffer(
                    cmd[0],
                    shown.create_info.image,
                    source,
                    buffer,
                    &[region],
                );
                d.cmd_pipeline_barrier(
                    cmd[0],
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::HOST,
                    vk::DependencyFlags::empty(),
                    &[vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::HOST_READ)],
                    &[],
                    &[],
                );
                d.end_command_buffer(cmd[0])?;
                let work = [vk::SubmitInfo::default().command_buffers(&cmd)];
                d.queue_submit(self.queue, &work, vk::Fence::null())?;
                d.queue_wait_idle(self.queue)?;
                let data = d.map_memory(memory, 0, bytes, vk::MemoryMapFlags::empty())?;
                let pixels =
                    core::slice::from_raw_parts(data.cast::<[u8; 4]>(), bytes as usize / 4)
                        .iter()
                        .map(|&[r, g, b, a]| u32::from_be_bytes([a, r, g, b]))
                        .collect();
                d.free_command_buffers(self.pool, &cmd);
                d.destroy_buffer(buffer, None);
                d.free_memory(memory, None);
                Ok(pixels)
            }
        }
    }
}
