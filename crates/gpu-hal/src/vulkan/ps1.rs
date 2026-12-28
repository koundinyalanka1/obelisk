//! PS1 drawing and scanout on a frontend-owned Vulkan queue.
use super::image::OwnedImage;
use super::pipeline::{one_pipeline, stage, with_shader};
use crate::gs::REGIONS;
use crate::raster::{Batch, DrawStats, DrawWait, Rasterizer, Readback, copy_vram};
use crate::vulkan::{borrow_dispatch, slot_index};
use ash::{Device, prelude::VkResult, vk};
use core::ptr;
use obelisk_abi::vulkan::{VulkanImage, VulkanInterface};

const VRAM_BYTES: usize = 1024 * 512 * 2;

#[derive(Default)]
struct Buffer {
    buffer: vk::Buffer,
    allocation: vk::DeviceMemory,
    mapped: *mut u8,
}

fn mapped_memory_type(types: &[vk::MemoryType], allowed: u32, prefer_local: bool) -> Option<usize> {
    use vk::MemoryPropertyFlags as Flags;
    let compatible = |(i, ty): &(usize, &vk::MemoryType)| {
        (allowed & (1 << i)) != 0
            && ty
                .property_flags
                .contains(Flags::HOST_VISIBLE | Flags::HOST_COHERENT)
            && !ty
                .property_flags
                .intersects(Flags::PROTECTED | Flags::DEVICE_COHERENT_AMD | Flags::LAZILY_ALLOCATED)
    };
    types
        .iter()
        .enumerate()
        .filter(compatible)
        .min_by_key(|(_, ty)| {
            let flags = ty.property_flags;
            (
                prefer_local && !flags.contains(Flags::DEVICE_LOCAL),
                !flags.contains(Flags::HOST_CACHED),
            )
        })
        .map(|(index, _)| index)
}

/// Width and height of the GS draw kernel's workgroup, its specialization
/// constants 0 and 1. Vulkan guarantees only 128 invocations.
fn gs_draw_group(lanes: u32) -> [u32; 2] {
    if lanes >= crate::gs::GS_DRAW_LANES {
        [16; 2]
    } else {
        [8; 2]
    }
}

#[cfg(feature = "gpu-timing")]
fn device_local_memory_type(types: &[vk::MemoryType], allowed: u32) -> Option<usize> {
    use vk::MemoryPropertyFlags as F;
    types
        .iter()
        .enumerate()
        .filter(|(i, ty)| {
            allowed & (1 << i) != 0
                && !ty
                    .property_flags
                    .intersects(F::PROTECTED | F::LAZILY_ALLOCATED | F::DEVICE_COHERENT_AMD)
        })
        .min_by_key(|(_, ty)| {
            let flags = ty.property_flags;
            (
                !flags.contains(F::DEVICE_LOCAL),
                flags.contains(F::HOST_VISIBLE),
            )
        })
        .map(|(index, _)| index)
}

fn cached_readback_memory_type(types: &[vk::MemoryType], allowed: u32) -> Option<(usize, bool)> {
    use vk::MemoryPropertyFlags as Flags;
    types
        .iter()
        .enumerate()
        .filter(|(i, ty)| {
            (allowed & (1 << i)) != 0
                && ty
                    .property_flags
                    .contains(Flags::HOST_VISIBLE | Flags::HOST_CACHED)
                && !ty.property_flags.intersects(
                    Flags::PROTECTED | Flags::DEVICE_COHERENT_AMD | Flags::LAZILY_ALLOCATED,
                )
        })
        .min_by_key(|(_, ty)| {
            let flags = ty.property_flags;
            (
                !flags.contains(Flags::HOST_COHERENT),
                flags.contains(Flags::DEVICE_LOCAL),
            )
        })
        .map(|(i, ty)| (i, ty.property_flags.contains(Flags::HOST_COHERENT)))
}

#[derive(Clone, Copy)]
enum BufferKind {
    Vram,
    GsVram,
    GsReadback,
    Work,
    #[cfg(feature = "gpu-timing")]
    Scratch,
    #[cfg(feature = "geometry-timing")]
    GuestCache,
}

impl Buffer {
    unsafe fn allocate(
        &mut self,
        device: &Device,
        memory: &[vk::MemoryType],
        size: usize,
        kind: BufferKind,
    ) -> VkResult<vk::MemoryPropertyFlags> {
        unsafe {
            let mut usage = match kind {
                BufferKind::GsVram => {
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_SRC
                        | vk::BufferUsageFlags::TRANSFER_DST
                }
                BufferKind::GsReadback => vk::BufferUsageFlags::TRANSFER_DST,
                _ => vk::BufferUsageFlags::STORAGE_BUFFER,
            };
            if cfg!(feature = "geometry-timing") {
                match kind {
                    BufferKind::Vram => usage |= vk::BufferUsageFlags::TRANSFER_DST,
                    BufferKind::Work => usage |= vk::BufferUsageFlags::TRANSFER_SRC,
                    BufferKind::GsVram | BufferKind::GsReadback => {}
                    #[cfg(feature = "gpu-timing")]
                    BufferKind::Scratch => {}
                    #[cfg(feature = "geometry-timing")]
                    BufferKind::GuestCache => {}
                }
            }
            self.buffer = device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size as u64)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = device.get_buffer_memory_requirements(self.buffer);
            let (ty, mapped) = match kind {
                #[cfg(feature = "gpu-timing")]
                BufferKind::Scratch => (
                    device_local_memory_type(memory, req.memory_type_bits),
                    false,
                ),
                BufferKind::GsReadback => (
                    cached_readback_memory_type(memory, req.memory_type_bits).map(|(i, _)| i),
                    true,
                ),
                _ => (mapped_memory_type(memory, req.memory_type_bits, true), true),
            };
            let ty = ty.ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
            let flags = memory[ty].property_flags;
            self.allocation = device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty as u32),
                None,
            )?;
            device.bind_buffer_memory(self.buffer, self.allocation, 0)?;
            if mapped {
                self.mapped = device
                    .map_memory(self.allocation, 0, size as u64, vk::MemoryMapFlags::empty())?
                    .cast();
            }
            Ok(flags)
        }
    }
    unsafe fn destroy(self, device: &Device) {
        unsafe {
            if !self.mapped.is_null() {
                device.unmap_memory(self.allocation);
            }
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.allocation, None);
        }
    }
}

#[derive(Default)]
struct Output {
    image: OwnedImage,
    size: [u32; 2],
}

use crate::raster::DRAW_SLOTS;

#[derive(Default)]
struct DrawSlot {
    origin: u64,
    work: Buffer,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    queries: vk::QueryPool,
    set: vk::DescriptorSet,
    pending: Option<vk::Fence>,
}

fn cancel_draws(fence: vk::Fence, current: &mut Option<vk::Fence>, parked: &mut [DrawSlot]) {
    for pending in core::iter::once(current).chain(parked.iter_mut().map(|slot| &mut slot.pending))
    {
        if *pending == Some(fence) {
            *pending = None;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Commands {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    set: vk::DescriptorSet,
    queries: vk::QueryPool,
}

/// The commands that read one region of the GS buffer.
#[derive(Clone, Copy, Default)]
struct GsSlot {
    commands: Commands,
    pending: bool,
}

#[derive(Default)]
struct ScanoutSlot {
    commands: Commands,
    pending: bool,
    completion: vk::Fence,
    // Scanout wraps vertically in the 512-line framebuffer, including RGB24.
    first_row: usize,
    rows: usize,
}

impl ScanoutSlot {
    fn reads(&self, upload: &core::ops::Range<usize>) -> bool {
        if !self.pending || self.rows == 0 || upload.is_empty() {
            return false;
        }
        let start = upload.start / 1024;
        let end = upload.end.div_ceil(1024);
        let bottom = self.first_row + self.rows;
        (start < bottom && self.first_row < end) || start < bottom.saturating_sub(512)
    }
}

const SCANOUT_SLOTS: usize = 2;

/// Eight lanes produce two pixels each. Only RGB555 aligns its first
/// lane to an earlier pixel when the source starts on a high halfword.
fn scanout_groups_x(width: u32, display_x: u32, depth24: bool) -> u32 {
    let skip = if depth24 { 0 } else { display_x & 1 };
    (width + skip).div_ceil(16)
}

#[cfg(feature = "geometry-timing")]
fn can_shuffle_prefix(properties: &vk::PhysicalDeviceSubgroupProperties<'_>) -> bool {
    use vk::SubgroupFeatureFlags as Features;
    properties.subgroup_size > 1
        && properties
            .supported_stages
            .contains(vk::ShaderStageFlags::COMPUTE)
        && properties
            .supported_operations
            .contains(Features::BASIC | Features::SHUFFLE | Features::BALLOT)
}

// A borrowed 1.0 instance need not expose the 1.1 properties entry point,
// even if the physical device itself supports Vulkan 1.1.
#[cfg(feature = "geometry-timing")]
unsafe fn shuffle_prefix_supported(instance: &ash::Instance, api: &VulkanInterface) -> bool {
    let Some(get_proc) = api.get_instance_proc_addr else {
        return false;
    };
    if unsafe { get_proc(api.instance, c"vkGetPhysicalDeviceProperties2".as_ptr()) }.is_none() {
        return false;
    }
    let mut subgroup = vk::PhysicalDeviceSubgroupProperties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut subgroup);
    unsafe { instance.get_physical_device_properties2(api.gpu, &mut properties) };
    can_shuffle_prefix(&subgroup)
}

pub struct Renderer {
    gs: bool,
    gs_submission: crate::gs::Submission,
    gs_work: [GsSlot; REGIONS],
    /// DISPFB1, DISPFB2 and BGCOLOR of the staged field.
    crtc: [u64; 3],
    api: VulkanInterface,
    device: Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    commands: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    vram: Buffer,
    vram_cached: bool,
    gs_controlled: bool,
    gs_readback: Buffer,
    gs_readback_coherent: bool,
    parked: [DrawSlot; DRAW_SLOTS - 1],
    cursor: usize,
    work: Buffer,
    #[cfg(feature = "gpu-timing")]
    scratch: Buffer,
    #[cfg(feature = "geometry-timing")]
    guest_cache: Buffer,
    #[cfg(feature = "gpu-timing")]
    timing: [vk::Pipeline; 4],
    descriptors: vk::DescriptorPool,
    bindings: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    set: vk::DescriptorSet,
    draw: vk::Pipeline,
    fill: vk::Pipeline,
    copy: vk::Pipeline,
    parallel_draw: vk::Pipeline,
    scanout: vk::Pipeline,
    outputs: [Output; 8],
    scans: [ScanoutSlot; SCANOUT_SLOTS],
    needs_vram: bool,
    cache_live: bool,
    submit_error: Option<vk::Result>,
    field: u64,
    origin: u64,
    draw_pending: Option<vk::Fence>,
    // The first occupied slot lends its command buffer and fence to the group.
    open: Option<Commands>,
    recorded: usize,
    readback: Readback,
    stats: Option<DrawStats>,
    queries: vk::QueryPool,
    timestamp_bits: u32,
    timestamp_period: f32,
}

// The owner serializes device calls and mapped memory access. Only submission
// touches the borrowed queue and uses the frontend's queue lock.
unsafe impl Send for Renderer {}

impl Renderer {
    /// # Safety
    /// Vulkan handles, dispatch and queue callbacks must describe a live frontend
    /// context. Call retire before a normal context destroy. On an unannounced
    /// context replacement, drop this object without calling the retired driver.
    pub unsafe fn new(api: VulkanInterface, profile: bool) -> VkResult<Self> {
        unsafe { Self::for_console(api, profile, false) }
    }

    /// # Safety
    /// Same frontend device lifetime and queue requirements as [Self::new].
    pub unsafe fn for_console(api: VulkanInterface, profile: bool, gs: bool) -> VkResult<Self> {
        unsafe { Self::with_lanes(api, profile, gs, crate::gs::GS_DRAW_LANES) }
    }

    /// `max_lanes` below [`crate::gs::GS_DRAW_LANES`] runs the GS draw kernel
    /// with 64 lanes even where the device can run all of them.
    ///
    /// # Safety
    /// Same contract as [`Self::for_console`].
    pub(crate) unsafe fn with_lanes(
        api: VulkanInterface,
        profile: bool,
        gs: bool,
        max_lanes: u32,
    ) -> VkResult<Self> {
        let (instance, device, _) = unsafe { borrow_dispatch(&api)? };
        let properties = unsafe { instance.get_physical_device_properties(api.gpu) };
        let version = properties.api_version;
        if vk::api_version_variant(version) != 0 || version < vk::API_VERSION_1_1 {
            return Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER);
        }
        let queues = unsafe { instance.get_physical_device_queue_family_properties(api.gpu) };
        if !queues.get(api.queue_index as usize).is_some_and(|q| {
            q.queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        }) {
            return Err(vk::Result::ERROR_FEATURE_NOT_PRESENT);
        }
        let memory = unsafe { instance.get_physical_device_memory_properties(api.gpu) };
        let mut renderer = Self {
            gs,
            gs_submission: Default::default(),
            gs_work: Default::default(),
            crtc: [0; 3],
            cache_live: false,
            api,
            device,
            memory,
            commands: Default::default(),
            cmd: Default::default(),
            fence: Default::default(),
            vram: Default::default(),
            vram_cached: false,
            gs_controlled: false,
            gs_readback: Default::default(),
            gs_readback_coherent: true,
            parked: Default::default(),
            cursor: 0,
            work: Default::default(),
            #[cfg(feature = "gpu-timing")]
            scratch: Default::default(),
            #[cfg(feature = "geometry-timing")]
            guest_cache: Default::default(),
            #[cfg(feature = "gpu-timing")]
            timing: Default::default(),
            descriptors: Default::default(),
            bindings: Default::default(),
            layout: Default::default(),
            set: Default::default(),
            draw: Default::default(),
            fill: Default::default(),
            copy: Default::default(),
            parallel_draw: Default::default(),
            scanout: Default::default(),
            outputs: Default::default(),
            scans: Default::default(),
            needs_vram: true,
            submit_error: None,
            field: 0,
            origin: 0,
            draw_pending: None,
            open: None,
            recorded: 0,
            readback: Readback::new(),
            stats: profile.then(DrawStats::default),
            queries: vk::QueryPool::null(),
            timestamp_bits: queues[api.queue_index as usize].timestamp_valid_bits,
            timestamp_period: properties.limits.timestamp_period,
        };
        let lanes = max_lanes.min(properties.limits.max_compute_work_group_invocations);
        if let Err(error) = unsafe { renderer.initialize(&instance, gs_draw_group(lanes)) } {
            unsafe { renderer.destroy() };
            return Err(error);
        }
        Ok(renderer)
    }

    #[cfg_attr(not(feature = "geometry-timing"), allow(unused_variables))]
    unsafe fn initialize(
        &mut self,
        instance: &ash::Instance,
        draw_group: [u32; 2],
    ) -> VkResult<()> {
        let d = &self.device;
        let types = &self.memory.memory_types[..self.memory.memory_type_count as usize];
        let compute = vk::ShaderStageFlags::COMPUTE;
        unsafe {
            if self.stats.is_some() && self.timestamp_bits > 0 && self.timestamp_period > 0.0 {
                // Failure to obtain optional timing must not prevent rendering.
                self.queries = d
                    .create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(2),
                        None,
                    )
                    .unwrap_or_default();
            }
            let (bytes, vram_kind) = if self.gs {
                (crate::gs::GS_BUFFER_SIZE, BufferKind::GsVram)
            } else {
                (VRAM_BYTES, BufferKind::Vram)
            };
            let vram_flags = self.vram.allocate(d, types, bytes, vram_kind)?;
            self.vram_cached = vram_flags.contains(vk::MemoryPropertyFlags::HOST_CACHED);
            if self.gs {
                if !self.vram_cached
                    && let Ok(flags) =
                        self.gs_readback
                            .allocate(d, types, 4 << 20, BufferKind::GsReadback)
                {
                    self.gs_readback_coherent =
                        flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
                }
            } else {
                self.work
                    .allocate(d, types, size_of::<Batch>(), BufferKind::Work)?;
                #[cfg(feature = "gpu-timing")]
                self.scratch.allocate(
                    d,
                    types,
                    crate::raster::SCRATCH_BYTES,
                    BufferKind::Scratch,
                )?;
                #[cfg(feature = "geometry-timing")]
                self.guest_cache.allocate(
                    d,
                    types,
                    Batch::CACHE_END - Batch::CACHE_START,
                    BufferKind::GuestCache,
                )?;
            }
            self.commands = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(self.api.queue_index)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            self.cmd = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.commands)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            self.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
            let set_count = (DRAW_SLOTS + SCANOUT_SLOTS) as u32;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: set_count * (3 + u32::from(cfg!(feature = "gpu-timing"))),
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: set_count,
                },
            ];
            self.descriptors = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(set_count)
                    .pool_sizes(&sizes),
                None,
            )?;
            let bindings = [
                vk::DescriptorType::STORAGE_BUFFER,
                vk::DescriptorType::STORAGE_BUFFER,
                vk::DescriptorType::STORAGE_IMAGE,
                vk::DescriptorType::STORAGE_BUFFER,
                #[cfg(feature = "gpu-timing")]
                vk::DescriptorType::STORAGE_BUFFER,
                #[cfg(feature = "geometry-timing")]
                vk::DescriptorType::STORAGE_BUFFER,
            ]
            .into_iter()
            .enumerate()
            .filter(|(i, _)| *i != 3 || !cfg!(feature = "geometry-timing"))
            .map(|(i, ty)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i as u32)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(compute)
            })
            .collect::<Vec<_>>();
            self.bindings = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let sets = [self.bindings];
            let constants = [vk::PushConstantRange {
                stage_flags: compute,
                offset: 0,
                size: 48,
            }];
            self.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&sets)
                    .push_constant_ranges(&constants),
                None,
            )?;
            self.set = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.descriptors)
                    .set_layouts(&sets),
            )?[0];
            if self.gs {
                let vram = [vk::DescriptorBufferInfo::default()
                    .buffer(self.vram.buffer)
                    .range(vk::WHOLE_SIZE)];
                d.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(self.set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&vram)],
                    &[],
                );
                for slot in &mut self.gs_work {
                    slot.commands = Commands {
                        cmd: d.allocate_command_buffers(
                            &vk::CommandBufferAllocateInfo::default()
                                .command_pool(self.commands)
                                .level(vk::CommandBufferLevel::PRIMARY)
                                .command_buffer_count(1),
                        )?[0],
                        fence: d.create_fence(&vk::FenceCreateInfo::default(), None)?,
                        set: self.set,
                        queries: vk::QueryPool::null(),
                    };
                }
            } else {
                const _: () = assert!(Batch::MATERIAL_OFFSET == 55360 * 4);
                let bind = |set, work| {
                    for (binding, buffer, offset, range) in [
                        (0, self.vram.buffer, 0, vk::WHOLE_SIZE),
                        (1, work, 0, vk::WHOLE_SIZE),
                        #[cfg(not(feature = "geometry-timing"))]
                        (3, work, Batch::MATERIAL_OFFSET as u64, vk::WHOLE_SIZE),
                        #[cfg(feature = "gpu-timing")]
                        (4, self.scratch.buffer, 0, vk::WHOLE_SIZE),
                        #[cfg(feature = "geometry-timing")]
                        (5, self.guest_cache.buffer, 0, vk::WHOLE_SIZE),
                    ] {
                        let info = [vk::DescriptorBufferInfo::default()
                            .buffer(buffer)
                            .offset(offset)
                            .range(range)];
                        d.update_descriptor_sets(
                            &[vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(binding)
                                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                                .buffer_info(&info)],
                            &[],
                        );
                    }
                };
                bind(self.set, self.work.buffer);
                for slot in &mut self.parked {
                    slot.work
                        .allocate(d, types, size_of::<Batch>(), BufferKind::Work)?;
                    slot.cmd = d.allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(self.commands)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(1),
                    )?[0];
                    slot.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
                    slot.set = d.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(self.descriptors)
                            .set_layouts(&sets),
                    )?[0];
                    if self.queries != vk::QueryPool::null() {
                        slot.queries = d.create_query_pool(
                            &vk::QueryPoolCreateInfo::default()
                                .query_type(vk::QueryType::TIMESTAMP)
                                .query_count(2),
                            None,
                        )?;
                    }
                    bind(slot.set, slot.work.buffer);
                }
            }
            for scan in &mut self.scans {
                let submission = &mut scan.commands;
                submission.cmd = d.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.commands)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )?[0];
                submission.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
                submission.set = d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(self.descriptors)
                        .set_layouts(&sets),
                )?[0];
                if self.queries != vk::QueryPool::null() {
                    submission.queries = d
                        .create_query_pool(
                            &vk::QueryPoolCreateInfo::default()
                                .query_type(vk::QueryType::TIMESTAMP)
                                .query_count(2),
                            None,
                        )
                        .unwrap_or_default();
                }
                // Scanout statically uses bindings 0 and 2 only.
                let vram = [vk::DescriptorBufferInfo::default()
                    .buffer(self.vram.buffer)
                    .range(vk::WHOLE_SIZE)];
                d.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(submission.set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&vram)],
                    &[],
                );
            }
            let specialized = |bytes, constants: &[u32]| {
                let entries: Vec<_> = (0..constants.len() as u32)
                    .map(|id| {
                        vk::SpecializationMapEntry::default()
                            .constant_id(id)
                            .offset(4 * id)
                            .size(4)
                    })
                    .collect();
                let data: Vec<u8> = constants.iter().flat_map(|c| c.to_ne_bytes()).collect();
                let values = vk::SpecializationInfo::default()
                    .map_entries(&entries)
                    .data(&data);
                with_shader(d, bytes, |module| {
                    let info = vk::ComputePipelineCreateInfo::default()
                        .stage(stage(module, compute).specialization_info(&values))
                        .layout(self.layout);
                    one_pipeline(
                        d,
                        d.create_compute_pipelines(vk::PipelineCache::null(), &[info], None),
                    )
                })
            };
            let pipeline = |bytes| specialized(bytes, &[]);
            if self.gs {
                self.fill = pipeline(include_bytes!(concat!(
                    env!("OUT_DIR"),
                    "/ps2_gs_bin.comp.spv"
                )))?;
                self.copy = pipeline(include_bytes!(concat!(
                    env!("OUT_DIR"),
                    "/ps2_gs_upload.comp.spv"
                )))?;
                self.draw = specialized(
                    include_bytes!(concat!(env!("OUT_DIR"), "/ps2_gs_draw.comp.spv")),
                    &draw_group,
                )?;
                self.scanout = pipeline(include_bytes!(concat!(
                    env!("OUT_DIR"),
                    "/ps2_gs_scanout.comp.spv"
                )))?;
                return Ok(());
            }
            #[cfg(feature = "geometry-timing")]
            let shaders = [
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_geometry_bin.comp.spv")).as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_geometry_prefix.comp.spv"))
                    .as_slice(),
                &[],
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_geometry_shade.comp.spv")).as_slice(),
            ];
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            let shaders = [
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_timing_bin.comp.spv")).as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_timing_prefix.comp.spv")).as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_timing_resolve.comp.spv")).as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_timing_shade.comp.spv")).as_slice(),
            ];
            // Select once at context creation. Keep the workgroup kernel
            // available if a driver rejects the optional SIMD pipeline.
            #[cfg(feature = "geometry-timing")]
            if shuffle_prefix_supported(instance, &self.api) {
                let bytes = include_bytes!(concat!(
                    env!("OUT_DIR"),
                    "/ps1_geometry_prefix_shuffle.comp.spv"
                ));
                match pipeline(bytes) {
                    Ok(prefix) => self.timing[1] = prefix,
                    Err(vk::Result::ERROR_DEVICE_LOST) => {
                        return Err(vk::Result::ERROR_DEVICE_LOST);
                    }
                    Err(_) => {}
                }
            }
            #[cfg(feature = "gpu-timing")]
            for (slot, shader) in self.timing.iter_mut().zip(shaders) {
                if *slot == vk::Pipeline::null() && !shader.is_empty() {
                    *slot = pipeline(shader)?;
                }
            }
            #[cfg(feature = "geometry-timing")]
            let serial = include_bytes!(concat!(env!("OUT_DIR"), "/ps1_geometry_serial.comp.spv"))
                .as_slice();
            #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
            let serial =
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_timing_serial.comp.spv")).as_slice();
            #[cfg(not(feature = "gpu-timing"))]
            let serial =
                include_bytes!(concat!(env!("OUT_DIR"), "/ps1_raster.comp.spv")).as_slice();
            self.draw = pipeline(serial)?;
            self.parallel_draw = pipeline(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/ps1_draw.comp.spv"
            )))?;
            self.fill = pipeline(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/ps1_fill.comp.spv"
            )))?;
            self.copy = pipeline(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/ps1_copy.comp.spv"
            )))?;
            self.scanout = pipeline(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/ps1_scanout.comp.spv"
            )))?;
        }
        Ok(())
    }

    fn draw_commands(&self) -> Commands {
        Commands {
            cmd: self.open.map_or(self.cmd, |w| w.cmd),
            fence: self.open.map_or(self.fence, |w| w.fence),
            set: self.set,
            queries: self.queries,
        }
    }

    fn record(&self, work: Commands, pipeline: vk::Pipeline) -> VkResult<()> {
        unsafe {
            if self.open.is_none() {
                self.device
                    .reset_command_buffer(work.cmd, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    work.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
            }
            if work.queries != vk::QueryPool::null() {
                self.device
                    .cmd_reset_query_pool(work.cmd, work.queries, 0, 2);
                self.device.cmd_write_timestamp(
                    work.cmd,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    work.queries,
                    0,
                );
            }
            self.device
                .cmd_bind_pipeline(work.cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.device.cmd_bind_descriptor_sets(
                work.cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[work.set],
                &[],
            );
        }
        Ok(())
    }

    fn end_pass(&self, work: Commands) {
        unsafe {
            let d = &self.device;
            if work.queries != vk::QueryPool::null() {
                d.cmd_write_timestamp(
                    work.cmd,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    work.queries,
                    1,
                );
            }
        }
    }

    fn finish_draw(&mut self, work: Commands) -> VkResult<()> {
        self.end_pass(work);
        self.origin = self.field;
        self.draw_pending = Some(work.fence);
        self.open = Some(work);
        self.recorded += 1;
        if !cfg!(feature = "geometry-timing") || self.recorded == DRAW_SLOTS {
            self.flush_open()?;
        }
        Ok(())
    }

    fn has_draws(&self) -> bool {
        self.open.is_some()
            || self.draw_pending.is_some()
            || self.parked.iter().any(|slot| slot.pending.is_some())
    }

    fn flush_open(&mut self) -> VkResult<()> {
        if let Some(error) = self.submit_error {
            return Err(error);
        }
        if let Some(work) = self.open {
            self.submit(work)?;
        }
        Ok(())
    }

    // Draw slots borrow a fence during recording, before the queue owns it.
    // Neither an end/reset error nor a rejected submission will signal it.
    // Invalidate the context for rendering, leaving earlier submissions to
    // queue_wait_idle at retirement. Never expose an incomplete cache.
    fn submit(&mut self, work: Commands) -> VkResult<()> {
        let result = self.submit_commands(work);
        self.open = None;
        self.recorded = 0;
        if let Err(error) = result {
            self.submit_error = Some(error);
            cancel_draws(work.fence, &mut self.draw_pending, &mut self.parked);
        }
        result
    }

    fn submit_commands(&self, work: Commands) -> VkResult<()> {
        unsafe {
            let d = &self.device;
            d.end_command_buffer(work.cmd)?;
            d.reset_fences(&[work.fence])?;
            let commands = [work.cmd];
            let submits = [vk::SubmitInfo::default().command_buffers(&commands)];
            self.api.lock_queue.unwrap()(self.api.handle);
            let result = d.queue_submit(self.api.queue, &submits, work.fence);
            self.api.unlock_queue.unwrap()(self.api.handle);
            result
        }
    }

    pub fn take_stats(&mut self) -> DrawStats {
        self.stats.as_mut().map(core::mem::take).unwrap_or_default()
    }

    // The existing draw/scanout fence has completed. Never wait for profiling.
    fn record_duration(&mut self, queries: vk::QueryPool, scanout: bool) {
        if queries == vk::QueryPool::null() {
            return;
        }
        let mut ticks = [0u64; 2];
        if unsafe {
            self.device.get_query_pool_results(
                queries,
                0,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64,
            )
        }
        .is_err()
        {
            return;
        }
        let mask = u64::MAX >> (64 - self.timestamp_bits);
        let ns = ((ticks[1].wrapping_sub(ticks[0]) & mask) as f64
            * f64::from(self.timestamp_period)) as u64;
        if let Some(stats) = &mut self.stats {
            if scanout {
                stats.scanout_ns += ns;
                stats.timed_scanouts += 1;
            } else {
                stats.draw_ns += ns;
                stats.timed_draws += 1;
            }
        }
    }

    fn finish_scanout(&mut self, index: usize) -> VkResult<()> {
        let slot = &mut self.scans[index];
        if slot.pending {
            let work = slot.commands;
            let start = self.stats.as_ref().map(|_| std::time::Instant::now());
            unsafe {
                self.device
                    .wait_for_fences(&[slot.completion], true, u64::MAX)?
            };
            if let (Some(start), Some(stats)) = (start, &mut self.stats) {
                stats.scanout_wait_host_ns += start.elapsed().as_nanos() as u64;
            }
            slot.pending = false;
            self.record_duration(work.queries, true);
        }
        Ok(())
    }

    // GPU writes are ordered by the scanout barrier. Mapped CPU writes need
    // completion only when the upload touches a row that scanout can read.
    fn before_vram_upload(&mut self, range: &core::ops::Range<usize>) -> VkResult<()> {
        for index in 0..self.scans.len() {
            if self.scans[index].reads(range) {
                self.finish_scanout(index)?;
            }
        }
        Ok(())
    }

    fn upload_vram(&mut self, vram: &[u16], batch: &mut Batch) -> VkResult<usize> {
        let mut result = Ok(());
        let bytes = batch.drain_uploads(|range| {
            if result.is_err() {
                return;
            }
            result = self.before_vram_upload(&range);
            if result.is_ok() {
                let changed = &vram[range.clone()];
                // Draw writers and any scanout reading these rows have retired.
                unsafe {
                    ptr::copy_nonoverlapping(
                        changed.as_ptr().cast(),
                        self.vram.mapped.add(2 * range.start),
                        size_of_val(changed),
                    );
                }
            }
        });
        if result.is_err() {
            batch.upload_all();
        }
        result.map(|()| bytes)
    }

    // When there is already a writer in flight, place a bounded CPU
    // edit on the same queue. Never overwrite a mapped buffer underneath
    // a shader. Seeds and large or fragmented uploads keep the host path.
    fn queued_runs(&self, batch: &Batch) -> Option<usize> {
        if cfg!(feature = "geometry-timing") && self.has_draws() {
            batch.queued_upload_runs()
        } else {
            None
        }
    }

    fn record_packed_edit(&self, vram: &[u16], batch: &mut Batch) -> usize {
        let mut regions = [vk::BufferCopy::default(); Batch::MAX_UPLOAD_RUNS];
        let mut count = 0;
        let bytes = batch.packed_uploads(|src, dst, size| {
            // wait_for_draws(Current) retired every user of this slot.
            // The coherent host writes become available at queue submission.
            let data = &vram[dst / 2..(dst + size) / 2];
            unsafe {
                ptr::copy_nonoverlapping(
                    data.as_ptr().cast::<u8>(),
                    self.work.mapped.add(src),
                    size,
                );
            }
            regions[count] = vk::BufferCopy {
                src_offset: src as u64,
                dst_offset: dst as u64,
                size: size as u64,
            };
            count += 1;
        });
        unsafe {
            self.device.cmd_copy_buffer(
                self.draw_commands().cmd,
                self.work.buffer,
                self.vram.buffer,
                &regions[..count],
            );
        }
        bytes
    }

    fn record_edit(&mut self, vram: &[u16], batch: &mut Batch, runs: usize) -> usize {
        use vk::{AccessFlags as Access, PipelineStageFlags as Stage};
        let compute = Stage::COMPUTE_SHADER;
        let transfer = Stage::TRANSFER;
        let shaders = Access::SHADER_READ | Access::SHADER_WRITE;
        let cmd = self.draw_commands().cmd;
        let barrier = |from, to, src, dst| self.barrier(cmd, from, to, src, dst);
        // Include earlier scanouts and consecutive uploads as well as draws.
        barrier(
            compute | transfer,
            transfer,
            shaders | Access::TRANSFER_WRITE,
            Access::TRANSFER_WRITE,
        );
        // Keep the existing inline path for small command counts. A
        // fragmented edit uses one copy command for all disjoint regions.
        let bytes = if runs > 64 {
            self.record_packed_edit(vram, batch)
        } else {
            batch.drain_uploads(|range| {
                let changed = &vram[range.clone()];
                unsafe {
                    let data =
                        core::slice::from_raw_parts(changed.as_ptr().cast(), size_of_val(changed));
                    // A run of coalesced full rows may exceed the Vulkan
                    // limit on a single inline update.
                    let mut offset = (range.start * 2) as u64;
                    for part in data.chunks(65536) {
                        self.device.cmd_update_buffer(
                            self.draw_commands().cmd,
                            self.vram.buffer,
                            offset,
                            part,
                        );
                        offset += part.len() as u64;
                    }
                }
            })
        };
        barrier(
            transfer,
            compute | Stage::HOST,
            Access::TRANSFER_WRITE,
            shaders | Access::HOST_READ,
        );
        if let Some(stats) = &mut self.stats {
            stats.queued_uploads += 1;
            stats.queued_upload_bytes += bytes as u64;
        }
        bytes
    }

    fn barrier(
        &self,
        cmd: vk::CommandBuffer,
        from: vk::PipelineStageFlags,
        to: vk::PipelineStageFlags,
        src: vk::AccessFlags,
        dst: vk::AccessFlags,
    ) {
        let access = vk::MemoryBarrier::default()
            .src_access_mask(src)
            .dst_access_mask(dst);
        let none = vk::DependencyFlags::empty();
        unsafe {
            self.device
                .cmd_pipeline_barrier(cmd, from, to, none, &[access], &[], &[]);
        }
    }

    /// Whether the frontend announces each context destroy, so that results
    /// may stay on the device.
    pub fn set_gs_controlled(&mut self, controlled: bool) {
        self.gs_controlled = controlled;
    }

    /// Wait until the device has finished with a region.
    fn wait_gs_region(&mut self, region: usize) -> VkResult<()> {
        let slot = &mut self.gs_work[region];
        if slot.pending {
            unsafe {
                self.device
                    .wait_for_fences(&[slot.commands.fence], true, u64::MAX)?;
            }
            slot.pending = false;
        }
        Ok(())
    }

    /// Wait for all GS passes on the device.
    fn wait_gs(&mut self) -> VkResult<()> {
        (0..REGIONS).try_for_each(|region| self.wait_gs_region(region))
    }

    /// Read local memory as on a device whose memory the host reads slowly.
    #[cfg(all(test, unix))]
    pub(crate) fn use_gs_readback(&mut self) -> VkResult<()> {
        let types = &self.memory.memory_types[..self.memory.memory_type_count as usize];
        let kind = BufferKind::GsReadback;
        if self.vram_cached {
            let flags = unsafe {
                self.gs_readback
                    .allocate(&self.device, types, 4 << 20, kind)?
            };
            self.gs_readback_coherent = flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            self.vram_cached = false;
        }
        Ok(())
    }

    /// The device's copy of local memory once it is idle.
    #[cfg(all(test, unix))]
    pub(crate) fn gs_vram(&mut self) -> &[u8] {
        self.wait_gs().unwrap();
        unsafe { core::slice::from_raw_parts(self.vram.mapped, 4 << 20) }
    }

    fn record_gs(&self, cmd: vk::CommandBuffer) {
        use vk::{AccessFlags as Access, PipelineStageFlags as Stage};
        let d = &self.device;
        let (compute, transfer) = (Stage::COMPUTE_SHADER, Stage::TRANSFER);
        let shaders = Access::SHADER_READ | Access::SHADER_WRITE;
        let writes = Access::SHADER_WRITE | Access::TRANSFER_WRITE;
        let (copies, passes) = self.gs_submission.work();
        // Earlier passes and scanouts still use local memory.
        self.barrier(
            cmd,
            compute | transfer,
            compute | transfer,
            writes,
            shaders | writes,
        );
        if !copies.is_empty() {
            let mut regions = [vk::BufferCopy::default(); 256];
            for (region, copy) in regions.iter_mut().zip(copies) {
                let [src_offset, dst_offset, size] = copy.map(u64::from);
                *region = vk::BufferCopy {
                    src_offset,
                    dst_offset,
                    size,
                };
            }
            let (buffer, regions) = (self.vram.buffer, &regions[..copies.len()]);
            unsafe { d.cmd_copy_buffer(cmd, buffer, buffer, regions) };
            self.barrier(cmd, transfer, compute, Access::TRANSFER_WRITE, shaders);
        }
        for info in passes {
            let raw_x = info[3] & 65535;
            let upload_pass = (raw_x & 32768) != 0;
            let x = raw_x & if upload_pass { 32767 } else { 16383 };
            let y = info[3] >> 16;
            if x == 0 || y == 0 {
                continue;
            }
            unsafe {
                d.cmd_push_constants(
                    cmd,
                    self.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    core::slice::from_raw_parts(info.as_ptr().cast(), 16),
                );
            }
            let stages = if upload_pass {
                &[self.copy][..]
            } else {
                &[self.fill, self.draw][..]
            };
            for &pipeline in stages {
                unsafe {
                    d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                    d.cmd_dispatch(cmd, x, y, 1);
                }
                self.barrier(cmd, compute, compute, Access::SHADER_WRITE, shaders);
            }
        }
        // For scanouts and copies on this queue, and for the host.
        self.barrier(
            cmd,
            compute | transfer,
            compute | transfer | Stage::HOST,
            writes,
            Access::SHADER_READ | Access::TRANSFER_READ | Access::HOST_READ,
        );
    }

    /// Start whatever the device does not have yet, without waiting for it.
    /// The batch stays, so that the CPU can still replay it.
    fn submit_gs(
        &mut self,
        vram: &[u8],
        dirty: &mut [u64; 8],
        batch: &mut crate::gs::Batch,
    ) -> VkResult<()> {
        if !self.gs {
            return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
        }
        if let Some(error) = self.submit_error {
            return Err(error);
        }
        let full = self.needs_vram;
        if !self.gs_submission.is_due(dirty, batch, full) {
            return Ok(());
        }
        let region = self.gs_submission.region();
        self.wait_gs_region(region)?;
        let mapped = self.vram.mapped;
        self.gs_submission
            .stage_parts(vram, dirty, batch, full, |offset, src| {
                assert!(offset + src.len() <= crate::gs::GS_BUFFER_SIZE);
                // SAFETY: A coherent mapping. The device has finished with
                // this region, and never writes to one.
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), mapped.add(offset), src.len()) }
            });
        let work = self.gs_work[region].commands;
        let started = self.record(work, self.fill).and_then(|()| {
            self.record_gs(work.cmd);
            self.submit(work)
        });
        if let Err(error) = started {
            // The staged pages exist nowhere else.
            self.submit_error = Some(error);
            return Err(error);
        }
        self.gs_work[region].pending = true;
        self.gs_submission.commit();
        self.needs_vram = false;
        Ok(())
    }

    /// Wait for the device and copy the needed pages that only it has.
    fn sync_gs_pages(
        &mut self,
        vram: &mut [u8],
        gpu_unmirrored: &mut [u64; 8],
        need_pages: [u64; 8],
    ) -> VkResult<()> {
        let mut copies = [vk::BufferCopy::default(); 256];
        let mut count = 0;
        let mut start = None;
        for page in 0..=512 {
            let hit = page < 512 && {
                let w = page / 64;
                let b = 1u64 << (page % 64);
                (gpu_unmirrored[w] & need_pages[w] & b) != 0
            };
            if hit {
                start.get_or_insert((page * 8192) as u64);
            } else if let Some(offset) = start.take() {
                let size = (page * 8192) as u64 - offset;
                copies[count] = vk::BufferCopy {
                    src_offset: offset,
                    dst_offset: offset,
                    size,
                };
                count += 1;
            }
        }
        if count == 0 {
            return Ok(());
        }
        let source = if self.vram_cached || self.gs_readback.mapped.is_null() {
            self.wait_gs()?;
            self.vram.mapped
        } else {
            // Uncached memory is slow to read. This follows the passes on the
            // queue, so its fence also waits for them.
            let work = Commands {
                cmd: self.cmd,
                fence: self.fence,
                set: self.set,
                queries: vk::QueryPool::null(),
            };
            unsafe {
                let d = &self.device;
                d.reset_command_buffer(work.cmd, vk::CommandBufferResetFlags::empty())?;
                d.begin_command_buffer(
                    work.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                d.cmd_copy_buffer(
                    work.cmd,
                    self.vram.buffer,
                    self.gs_readback.buffer,
                    &copies[..count],
                );
            }
            self.barrier(
                work.cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::HOST_READ,
            );
            self.submit(work)?;
            unsafe {
                self.device.wait_for_fences(&[work.fence], true, u64::MAX)?;
                if !self.gs_readback_coherent {
                    self.device.invalidate_mapped_memory_ranges(&[
                        vk::MappedMemoryRange::default()
                            .memory(self.gs_readback.allocation)
                            .size(vk::WHOLE_SIZE),
                    ])?;
                }
            }
            self.gs_readback.mapped
        };
        // SAFETY: The device has finished writing the needed pages.
        let source = unsafe { core::slice::from_raw_parts(source, 4 << 20) };
        crate::gs::copy_dirty_pages(source, vram, gpu_unmirrored, need_pages);
        Ok(())
    }

    pub fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut crate::gs::Batch,
        need_pages: [u64; 8],
    ) -> VkResult<()> {
        self.submit_gs(vram, dirty, batch)?;
        batch.mark(gpu_unmirrored);
        // Without an announced destroy no result may stay on the device alone.
        let pages = if self.gs_controlled {
            need_pages
        } else {
            [u64::MAX; 8]
        };
        self.sync_gs_pages(vram, gpu_unmirrored, pages)?;
        batch.clear();
        Ok(())
    }

    /// Start the work of a field, which [`Self::frame`] then shows. Without an
    /// announced destroy the batch stays until the next resolve.
    pub fn stage_gs(&mut self, gs: &mut crate::gs::Reference) -> VkResult<()> {
        let resident = self.gs_controlled && gs.has_backend();
        let (vram, dirty, gpu_unmirrored, batch, crtc) = gs.vram_and_state_mut();
        self.submit_gs(vram, dirty, batch)?;
        if resident {
            batch.mark(gpu_unmirrored);
            batch.clear();
        }
        self.crtc = crtc;
        self.field += 1;
        Ok(())
    }

    pub fn stage(&mut self, vram: &[u16], uploads: &mut Batch) -> VkResult<()> {
        self.stage_uploads(vram, uploads)?;
        self.field += 1;
        Ok(())
    }

    fn stage_uploads(&mut self, vram: &[u16], uploads: &mut Batch) -> VkResult<()> {
        if self.gs {
            return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
        }
        if let Some(error) = self.submit_error {
            return Err(error);
        }
        assert_eq!(size_of_val(vram), VRAM_BYTES);
        if self.needs_vram {
            uploads.upload_all();
            self.needs_vram = false;
        }
        if !uploads.has_upload() {
            return Ok(());
        }
        let bytes = if let Some(runs) = self.queued_runs(uploads) {
            // The previous in-flight draw is still tracked by the guest.
            // Park it and let the same resolve retire this upload as well.
            self.rotate();
            if !self.wait_for_draws(DrawWait::Current) {
                return Err(vk::Result::ERROR_DEVICE_LOST);
            }
            let work = self.draw_commands();
            self.record(work, self.draw)?;
            let bytes = self.record_edit(vram, uploads, runs);
            self.finish_draw(work)?;
            bytes
        } else {
            if !self.wait_for_draws(DrawWait::Upload) {
                return Err(vk::Result::ERROR_DEVICE_LOST);
            }
            self.upload_vram(vram, uploads)?
        };
        if let Some(stats) = &mut self.stats {
            stats.stage_bytes += bytes as u64;
        }
        Ok(())
    }

    pub fn frame(
        &mut self,
        index: u32,
        mask: u32,
        size: [u32; 2],
        display: [u32; 4],
    ) -> VkResult<VulkanImage> {
        if let Some(error) = self.submit_error {
            return Err(error);
        }
        let slot = slot_index(index, mask).ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let scan_index = slot % SCANOUT_SLOTS;
        self.finish_scanout(scan_index)?;
        let mut work = self.scans[scan_index].commands;
        if let Some(group) = self.open {
            work.cmd = group.cmd;
            work.fence = group.fence;
        }
        let out = &mut self.outputs[slot];
        let [width, height] = size;
        let d = &self.device;
        unsafe {
            if out.size != size {
                let mut image = OwnedImage::default();
                let info = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .flags(vk::ImageCreateFlags::MUTABLE_FORMAT)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .usage(
                        vk::ImageUsageFlags::STORAGE
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC,
                    );
                let types = &self.memory.memory_types[..self.memory.memory_type_count as usize];
                if let Err(err) = image.allocate(d, types, &info) {
                    image.destroy(d);
                    return Err(err);
                }
                core::mem::replace(&mut out.image, image).destroy(d);
                out.size = size;
            }
            let view = out.image.view_info();
            let image = VulkanImage {
                image_view: out.image.view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                create_info: view,
            };
            let descriptor = [vk::DescriptorImageInfo::default()
                .image_view(image.image_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            d.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(work.set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&descriptor)],
                &[],
            );
            self.record(work, self.scanout)?;
            let barrier = vk::ImageMemoryBarrier::default()
                .image(view.image)
                .subresource_range(view.subresource_range)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
            d.cmd_pipeline_barrier(
                work.cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE)],
            );
            let constants = crate::gs::scanout_constants(display, self.crtc, self.gs);
            d.cmd_push_constants(
                work.cmd,
                self.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                core::slice::from_raw_parts(constants.as_ptr().cast(), 48),
            );
            let groups_x = scanout_groups_x(width, display[0], display[2] != 0);
            d.cmd_dispatch(work.cmd, groups_x, height.div_ceil(8), 1);
            d.cmd_pipeline_barrier(
                work.cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(image.image_layout)
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ)],
            );
            self.end_pass(work);
            self.submit(work)?;
            let scan = &mut self.scans[scan_index];
            scan.pending = true;
            scan.completion = work.fence;
            scan.first_row = display[1] as usize & 511;
            scan.rows = if display[3] == 0 {
                0
            } else {
                height.min(512) as usize
            };
            Ok(image)
        }
    }

    /// # Safety
    /// The original context and queue callbacks must still be live.
    pub unsafe fn retire(self) {
        unsafe {
            self.api.lock_queue.unwrap()(self.api.handle);
            let idle = self.device.queue_wait_idle(self.api.queue);
            self.api.unlock_queue.unwrap()(self.api.handle);
            if matches!(idle, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST)) {
                self.destroy();
            }
        }
    }
    unsafe fn destroy(self) {
        let d = &self.device;
        unsafe {
            d.destroy_command_pool(self.commands, None);
            d.destroy_query_pool(self.queries, None);
            d.destroy_fence(self.fence, None);
            for slot in self.gs_work {
                d.destroy_fence(slot.commands.fence, None);
            }
            d.destroy_descriptor_pool(self.descriptors, None);
            d.destroy_pipeline(self.scanout, None);
            d.destroy_pipeline(self.draw, None);
            d.destroy_pipeline(self.fill, None);
            d.destroy_pipeline(self.copy, None);
            d.destroy_pipeline(self.parallel_draw, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.bindings, None);
            for scan in self.scans {
                d.destroy_fence(scan.commands.fence, None);
                d.destroy_query_pool(scan.commands.queries, None);
            }
            for slot in self.outputs {
                slot.image.destroy(d);
            }
            #[cfg(feature = "gpu-timing")]
            {
                for pipeline in self.timing {
                    d.destroy_pipeline(pipeline, None);
                }
                self.scratch.destroy(d);
                #[cfg(feature = "geometry-timing")]
                self.guest_cache.destroy(d);
            }
            for slot in self.parked {
                d.destroy_fence(slot.fence, None);
                d.destroy_query_pool(slot.queries, None);
                slot.work.destroy(d);
            }
            self.gs_readback.destroy(d);
            self.work.destroy(d);
            self.vram.destroy(d);
        }
    }
}

impl Renderer {
    fn rotate(&mut self) {
        if self.parked.is_empty() {
            return;
        }
        let slot = &mut self.parked[self.cursor];
        self.cursor = (self.cursor + 1) % DRAW_SLOTS.saturating_sub(1).max(1);
        core::mem::swap(&mut self.cmd, &mut slot.cmd);
        core::mem::swap(&mut self.queries, &mut slot.queries);
        core::mem::swap(&mut self.fence, &mut slot.fence);
        core::mem::swap(&mut self.set, &mut slot.set);
        core::mem::swap(&mut self.work, &mut slot.work);
        core::mem::swap(&mut self.draw_pending, &mut slot.pending);
        core::mem::swap(&mut self.origin, &mut slot.origin);
    }

    fn complete_batch(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: Option<&mut Batch>,
    ) -> bool {
        if !self.resolve(vram, written) {
            return false;
        }
        if let Some(batch) = batch {
            unsafe {
                let [offset, length] = batch.receipt_range();
                ptr::copy_nonoverlapping(
                    self.work.mapped.add(offset),
                    ptr::from_mut(batch).cast::<u8>().add(offset),
                    length,
                );
                ptr::copy_nonoverlapping(
                    self.work.mapped,
                    ptr::from_mut(batch).cast(),
                    batch.result_len(),
                );
            }
        }
        true
    }
}

impl Renderer {
    fn enqueue_batch(
        &mut self,
        vram: &[u16],
        batch: &mut Batch,
    ) -> Option<core::ops::Range<usize>> {
        if self.gs {
            return None;
        }
        if self.submit_error.is_some() || size_of_val(vram) != VRAM_BYTES {
            return None;
        }
        let start = self.stats.as_ref().map(DrawStats::begin_enqueue);
        let written = if crate::raster::RESIDENT_VRAM {
            batch.written()?
        } else {
            self.readback.prepare(batch)?
        };
        if self.needs_vram {
            batch.upload_all();
            self.needs_vram = false;
        }
        let seed = cfg!(feature = "geometry-timing") && (!self.cache_live || batch.seed_cache);
        let queued = if seed { None } else { self.queued_runs(batch) };
        if (seed || (batch.has_upload() && queued.is_none()))
            && !self.wait_for_draws(DrawWait::Upload)
        {
            return None;
        }
        if self.draw_pending.is_some() {
            self.rotate();
        }
        if !self.wait_for_draws(DrawWait::Current) {
            return None;
        }
        let copying = start.map(|_| std::time::Instant::now());
        #[cfg(feature = "geometry-timing")]
        if seed {
            unsafe {
                ptr::copy_nonoverlapping(
                    ptr::from_ref(batch).cast::<u8>().add(Batch::CACHE_START),
                    self.guest_cache.mapped,
                    Batch::CACHE_END - Batch::CACHE_START,
                );
            }
        }
        let uploaded;
        let parts = batch.uploads();
        let data = ptr::from_mut(batch).cast::<u8>();
        unsafe {
            for [mut offset, mut len] in parts {
                if cfg!(feature = "geometry-timing")
                    && offset == 0
                    && len > Batch::CACHE_END
                    && self.cache_live
                    && !batch.seed_cache
                {
                    ptr::copy_nonoverlapping(data, self.work.mapped, Batch::CACHE_START);
                    offset = Batch::CACHE_END;
                    len -= offset;
                }
                ptr::copy_nonoverlapping(data.add(offset), self.work.mapped.add(offset), len);
            }
            if let (Some(copying), Some(stats)) = (copying, &mut self.stats) {
                stats.batch_copy_ns += copying.elapsed().as_nanos() as u64;
            }
            let (pipeline, groups) = if batch.draw_groups != 0 {
                (self.parallel_draw, batch.draw_groups)
            } else {
                let rows = batch.parallel_transfer_rows();
                let pipeline = if rows == 0 {
                    self.draw
                } else if batch.kind == crate::raster::COPY {
                    self.copy
                } else {
                    self.fill
                };
                (pipeline, rows)
            };
            let passes = batch.timing_groups();
            #[cfg(feature = "gpu-timing")]
            let first = passes
                .as_ref()
                .and_then(|counts| counts.iter().position(|&n| n != 0));
            #[cfg(feature = "gpu-timing")]
            let pipeline = first.map_or(pipeline, |i| self.timing[i]);
            let work = self.draw_commands();
            self.record(work, pipeline).ok()?;
            uploaded = if let Some(runs) = queued {
                self.record_edit(vram, batch, runs)
            } else {
                self.upload_vram(vram, batch).ok()?
            };
            if passes.is_none() {
                self.device.cmd_dispatch(work.cmd, groups.max(1), 1, 1);
            }
            #[cfg(feature = "gpu-timing")]
            if let Some(counts) = passes {
                let first = first?;
                for (i, count) in counts.into_iter().enumerate().skip(first) {
                    if count == 0 {
                        continue;
                    }
                    if i != first {
                        let compute = vk::PipelineStageFlags::COMPUTE_SHADER;
                        self.device.cmd_pipeline_barrier(
                            work.cmd,
                            compute,
                            compute,
                            vk::DependencyFlags::empty(),
                            &[vk::MemoryBarrier::default()
                                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                                .dst_access_mask(
                                    vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                                )],
                            &[],
                            &[],
                        );
                        self.device.cmd_bind_pipeline(
                            work.cmd,
                            vk::PipelineBindPoint::COMPUTE,
                            self.timing[i],
                        );
                    }
                    self.device.cmd_dispatch(work.cmd, count, 1, 1);
                }
            }
            self.device.cmd_pipeline_barrier(
                work.cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::HOST_READ
                            | vk::AccessFlags::SHADER_READ
                            | vk::AccessFlags::SHADER_WRITE,
                    )],
                &[],
                &[],
            );
            if self.finish_draw(work).is_err() {
                return None;
            }
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.end_enqueue(start);
            stats.submitted(batch, uploaded, parts);
        }
        self.cache_live = true;
        Some(written)
    }
}

impl Rasterizer for Renderer {
    #[cfg(feature = "geometry-timing")]
    fn snapshot_cache(&mut self, batch: &mut Batch) -> bool {
        if self.submit_error.is_some() || self.has_draws() {
            return false;
        }
        if self.cache_live {
            let start = Batch::CACHE_START;
            unsafe {
                ptr::copy_nonoverlapping(
                    self.guest_cache.mapped,
                    core::ptr::from_mut(batch).cast::<u8>().add(start),
                    Batch::CACHE_END - start,
                );
            }
        }
        true
    }
    fn vram_visibility(&self) -> crate::raster::VramVisibility {
        if crate::raster::RESIDENT_VRAM {
            crate::raster::VramVisibility::BeforeFrontend
        } else {
            crate::raster::VramVisibility::Immediate
        }
    }

    fn read_tiles(
        &mut self,
        vram: &mut [u16],
        tiles: &crate::raster::VramTiles,
        edits: &Batch,
    ) -> bool {
        if self.submit_error.is_some()
            || self.has_draws()
            || self.needs_vram
            || vram.len() != 1024 * 512
        {
            return false;
        }
        // The single native writer has retired and the renderer lock excludes another submit.
        let pixels = unsafe { core::slice::from_raw_parts(self.vram.mapped.cast(), vram.len()) };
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

    fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
        let Some(written) = self.enqueue(vram, batch) else {
            return false;
        };
        let needs_results = !cfg!(feature = "geometry-timing")
            && batch.draw_groups == 0
            && batch.parallel_transfer_rows() == 0;
        self.complete_batch(vram, written, needs_results.then_some(batch))
    }

    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn resolve_timing(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: &mut Batch,
    ) -> bool {
        self.complete_batch(vram, written, Some(batch))
    }

    fn enqueue(&mut self, vram: &mut [u16], batch: &mut Batch) -> Option<core::ops::Range<usize>> {
        self.enqueue_batch(vram, batch)
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn enqueue_timing(
        &mut self,
        source: &[u16],
        batch: &mut Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.enqueue_batch(source, batch)
    }
    fn resolve(&mut self, vram: &mut [u16], written: core::ops::Range<usize>) -> bool {
        if written.end > vram.len()
            || size_of_val(vram) != VRAM_BYTES
            || !self.wait_for_draws(DrawWait::Readback)
        {
            return false;
        }
        if !crate::raster::RESIDENT_VRAM {
            // Every queued writer has retired. The renderer lock owns this mapping.
            let pixels =
                unsafe { core::slice::from_raw_parts(self.vram.mapped.cast(), vram.len()) };
            copy_vram(
                pixels,
                vram,
                written,
                Some(&self.readback),
                self.stats.as_mut(),
            );
        } else if let Some(stats) = &mut self.stats {
            stats.enclosing_bytes += (written.len() * 2) as u64;
        }
        true
    }
}

impl Renderer {
    /// Reusing the current command buffer only requires its own fence. CPU
    /// access to shared VRAM or cache storage requires every pending writer.
    fn wait_for_draws(&mut self, scope: DrawWait) -> bool {
        if self.submit_error.is_some() {
            return false;
        }
        let all = !matches!(scope, DrawWait::Current);
        if !all && self.draw_pending.is_none() {
            return true;
        }
        if (all
            || self
                .open
                .is_some_and(|w| Some(w.fence) == self.draw_pending))
            && self.flush_open().is_err()
        {
            return false;
        }
        let mut fences = [vk::Fence::null(); DRAW_SLOTS];
        let mut count = 0;
        for fence in self
            .draw_pending
            .into_iter()
            .chain(self.parked.iter().filter(|_| all).filter_map(|s| s.pending))
        {
            if !fences[..count].contains(&fence) {
                fences[count] = fence;
                count += 1;
            }
        }
        let fences = &fences[..count];
        if fences.is_empty() {
            return true;
        }
        let unfinished = if self
            .stats
            .as_ref()
            .is_some_and(|s| s.timing_field_end.is_some())
        {
            fences
                .iter()
                .try_fold(false, |pending, &fence| {
                    unsafe { self.device.get_fence_status(fence) }.map(|done| pending || !done)
                })
                .ok()
        } else {
            None
        };
        let start = self.stats.as_ref().map(|_| std::time::Instant::now());
        if unsafe { self.device.wait_for_fences(fences, true, u64::MAX) }.is_err() {
            return false;
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.record_wait(
                start.elapsed().as_nanos() as u64,
                unfinished,
                scope,
                self.field - self.origin,
            );
        }
        // Retire every borrower before the owner can reset the fence.
        if self.draw_pending.is_some_and(|f| fences.contains(&f)) {
            self.draw_pending = None;
            self.record_duration(self.queries, false);
        }
        for i in 0..self.parked.len() {
            if self.parked[i].pending.is_some_and(|f| fences.contains(&f)) {
                self.parked[i].pending = None;
                self.record_duration(self.parked[i].queries, false);
            }
        }
        for i in 0..self.scans.len() {
            if self.scans[i].pending && fences.contains(&self.scans[i].completion) {
                self.scans[i].pending = false;
                self.record_duration(self.scans[i].commands.queries, true);
            }
        }
        if let (Some(start), Some(stats)) = (start, &mut self.stats) {
            stats.resolve_host_ns += start.elapsed().as_nanos() as u64;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_group_leaves_no_borrowers_or_unrelated_cancellations() {
        use ash::vk::Handle;
        let rejected = vk::Fence::from_raw(1);
        let submitted = vk::Fence::from_raw(2);
        for mut current in [None, Some(rejected)] {
            let mut slots = [rejected, submitted, rejected].map(|fence| DrawSlot {
                pending: Some(fence),
                ..Default::default()
            });
            cancel_draws(rejected, &mut current, &mut slots);
            assert!(current.is_none());
            assert_eq!(slots.map(|s| s.pending), [None, Some(submitted), None]);
        }
    }

    #[test]
    fn gs_draw_kernel_fits_the_device_workgroup_limit() {
        for (limit, expected) in [
            (128, [8, 8]),
            (255, [8, 8]),
            (256, [16, 16]),
            (1024, [16, 16]),
        ] {
            let group = gs_draw_group(limit);
            assert_eq!(group, expected, "limit {limit}");
            assert!(group.iter().product::<u32>() <= limit);
        }
        // OpDecorate is opcode 71, and SpecId is decoration 1. Without both
        // constants the driver would keep the shader's default of 64 lanes.
        let shader = include_bytes!(concat!(env!("OUT_DIR"), "/ps2_gs_draw.comp.spv"));
        let words: Vec<_> = shader
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        let (mut at, mut ids) = (5, Vec::new());
        while at < words.len() {
            if words[at] & 0xffff == 71 && words[at + 2] == 1 {
                ids.push(words[at + 3]);
            }
            at += (words[at] >> 16) as usize;
        }
        ids.sort_unstable();
        assert_eq!(ids, [0, 1]);
    }

    #[test]
    fn scanout_covers_each_visible_word_even_across_row_wrap() {
        for x in [0, 1, 1022, 1023] {
            for width in 1..=1024 {
                let first = x / 2;
                let last = (x + width - 1) / 2;
                assert_eq!(
                    scanout_groups_x(width, x, false),
                    (last - first + 1).div_ceil(8)
                );
                assert_eq!(scanout_groups_x(width, x, true), width.div_ceil(16));
            }
        }
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn prefix_shuffle_requires_compute_ballot_and_shuffle() {
        use vk::SubgroupFeatureFlags as F;
        let needed = F::BASIC | F::BALLOT | F::SHUFFLE;
        let mut p = vk::PhysicalDeviceSubgroupProperties::default()
            .subgroup_size(4)
            .supported_stages(vk::ShaderStageFlags::COMPUTE)
            .supported_operations(needed);
        for size in [1, 4, 8, 16, 32, 64, 128] {
            p.subgroup_size = size;
            assert_eq!(can_shuffle_prefix(&p), size > 1);
        }
        for missing in [F::BASIC, F::BALLOT, F::SHUFFLE] {
            p.supported_operations = needed & !missing;
            assert!(!can_shuffle_prefix(&p));
        }
        p.supported_operations = needed;
        p.supported_stages = vk::ShaderStageFlags::FRAGMENT;
        assert!(!can_shuffle_prefix(&p));
    }

    #[test]
    fn bounded_queue_edits_keep_sparse_gaps_and_reject_oversize_transfers() {
        let mut batch = Batch::new();
        assert_eq!(batch.queued_upload_runs(), None);
        batch.clear_upload();
        assert_eq!(batch.queued_upload_runs(), None);
        for y in 0..32 {
            batch.upload_span(y * 1024, 0, 1024);
        }
        assert_eq!(batch.queued_upload_runs(), Some(32));
        batch.upload_span(32 * 1024, 0, 1);
        assert_eq!(batch.queued_upload_runs(), Some(33));
        for y in 32..256 {
            batch.upload_span(y * 1024, 0, 1024);
        }
        assert_eq!(batch.queued_upload_runs(), None);
        batch.clear_upload();
        for y in 0..32 {
            batch.upload_span(y * 1024, 1023, 2);
        }
        assert_eq!(batch.queued_upload_runs(), Some(64));
        batch.upload_span(0, 64, 1);
        assert_eq!(batch.queued_upload_runs(), Some(65));
        let mut runs = Vec::new();
        assert_eq!(batch.drain_uploads(|range| runs.push(range)), 65 * 32);
        assert_eq!(&runs[..3], &[0..16, 64..80, 1008..1024]);
        assert_eq!(batch.queued_upload_runs(), None);
    }

    #[test]
    fn scanout_upload_hazards_wrap_at_the_bottom_of_vram() {
        let mut slot = ScanoutSlot {
            pending: true,
            first_row: 510,
            rows: 4,
            ..Default::default()
        };
        assert!(slot.reads(&(511 * 1024 + 1023..512 * 1024)));
        assert!(slot.reads(&(1023..1025)));
        assert!(!slot.reads(&(2 * 1024..510 * 1024)));
        assert!(!slot.reads(&(0..0)));
        slot.rows = 0;
        assert!(!slot.reads(&(0..512 * 1024)));
        slot.rows = 512;
        assert!(slot.reads(&(509 * 1024..510 * 1024)));
        slot.pending = false;
        assert!(!slot.reads(&(0..512 * 1024)));
    }

    #[test]
    fn mapped_vram_prefers_eligible_local_memory_and_keeps_a_coherent_fallback() {
        use vk::MemoryPropertyFlags as F;
        let mapped = F::HOST_VISIBLE | F::HOST_COHERENT;
        let local = mapped | F::DEVICE_LOCAL;
        let memory = [mapped, local | F::PROTECTED, local, F::DEVICE_LOCAL]
            .map(|flags| vk::MemoryType::default().property_flags(flags));
        assert_eq!(mapped_memory_type(&memory, 15, true), Some(2));
        assert_eq!(mapped_memory_type(&memory, 15, false), Some(0));
        assert_eq!(mapped_memory_type(&memory, 11, true), Some(0));
        assert_eq!(mapped_memory_type(&memory, 10, true), None);

        let cached = F::HOST_CACHED;
        let types = [
            mapped | cached,
            local,
            local | cached,
            local | cached,
            F::HOST_VISIBLE | cached,
            local | cached | F::PROTECTED,
        ]
        .map(|flags| vk::MemoryType::default().property_flags(flags));
        assert_eq!(mapped_memory_type(&types, 63, true), Some(2));
        assert_eq!(mapped_memory_type(&types, 3, true), Some(1));
        assert_eq!(mapped_memory_type(&types, 63, false), Some(0));
        assert_eq!(mapped_memory_type(&types, 48, true), None);
    }

    #[cfg(feature = "gpu-timing")]
    #[test]
    fn scratch_prefers_unmapped_local_memory_and_rejects_special_heaps() {
        use vk::MemoryPropertyFlags as F;
        let host = F::HOST_VISIBLE | F::HOST_COHERENT;
        let local = F::DEVICE_LOCAL;
        let memory = [
            host,
            local | host,
            local,
            local | F::PROTECTED,
            F::LAZILY_ALLOCATED | local,
            host | F::DEVICE_COHERENT_AMD,
        ]
        .map(|flags| vk::MemoryType::default().property_flags(flags));
        assert_eq!(device_local_memory_type(&memory, 63), Some(2));
        assert_eq!(device_local_memory_type(&memory, 3), Some(1));
        assert_eq!(device_local_memory_type(&memory, 1), Some(0));
        assert_eq!(device_local_memory_type(&memory, 56), None);
    }
}
