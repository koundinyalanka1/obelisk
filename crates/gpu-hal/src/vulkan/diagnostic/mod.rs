use super::{SLOT_COUNT, borrow_dispatch, is_vulkan_v5, slot_index};
use ash::{Device, Instance, prelude::VkResult, vk};
use obelisk_abi::vulkan::{VulkanImage, VulkanInterface};
mod passes;
mod resources;
use resources::{ImagePlan, SlotImages};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    LocalRead,
    Subpass,
    Copy,
}

pub(crate) struct Targets {
    pub generated: vk::Image,
    pub generated_view: vk::ImageView,
    pub intermediate: vk::Image,
    pub intermediate_view: vk::ImageView,
    pub output: vk::Image,
    pub output_view: vk::ImageView,
    pub copy: vk::Image,
    pub copy_view: vk::ImageView,
}

#[repr(C, align(64))]
struct Slot {
    command: vk::CommandBuffer,
    frontend_image: VulkanImage,
    bindings: passes::SlotBindings,
    images: SlotImages,
}

pub struct Renderer {
    device: Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    passes: passes::Passes,
    slots: Vec<Slot>,
}

unsafe fn validate_target(
    instance: &Instance,
    iface: &VulkanInterface,
    plan: &ImagePlan,
) -> VkResult<vk::PhysicalDeviceMemoryProperties> {
    let gpu = iface.gpu;
    if !unsafe { instance.enumerate_physical_devices()? }.contains(&gpu) {
        return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
    }
    let version = unsafe { instance.get_physical_device_properties(gpu) }.api_version;
    if vk::api_version_variant(version) != 0 || version < vk::API_VERSION_1_1 {
        return Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER);
    }
    let families = unsafe { instance.get_physical_device_queue_family_properties(gpu) };
    let required = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    if !families
        .get(iface.queue_index as usize)
        .is_some_and(|family| family.queue_count != 0 && family.queue_flags.contains(required))
    {
        return Err(vk::Result::ERROR_FEATURE_NOT_PRESENT);
    }
    unsafe { plan.validate(instance, gpu)? };
    Ok(unsafe { instance.get_physical_device_memory_properties(gpu) })
}

impl Renderer {
    #[doc = "# Safety"]
    #[doc = "Non-null handles and entry points must belong to one live Vulkan 1.1+ frontend context,"]
    #[doc = "with the queue in the stated family. Keep them valid during preparation and GPU use."]
    #[doc = "`LocalRead` requires dynamic rendering and dynamic rendering local read to be enabled"]
    #[doc = "on this logical device, not merely supported by the GPU."]
    pub unsafe fn prepare(iface: &VulkanInterface, tier: Tier) -> Result<Self, vk::Result> {
        iface
            .set_command_buffers
            .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let (instance, device, gdpa) = unsafe { borrow_dispatch(iface)? };
        let plan = ImagePlan::new(tier);
        let memory = unsafe { validate_target(&instance, iface, &plan)? };
        let types = memory
            .memory_types
            .get(..memory.memory_type_count as usize)
            .filter(|types| !types.is_empty())
            .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(SLOT_COUNT)
            .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;

        let pool_info = vk::CommandPoolCreateInfo::default().queue_family_index(iface.queue_index);
        let pool = unsafe { device.create_command_pool(&pool_info, None)? };
        let passes = match unsafe { passes::Passes::new(&instance, &device, tier, gdpa) } {
            Ok(passes) => passes,
            Err(error) => {
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(error);
            }
        };
        let mut renderer = Self {
            device,
            queue: iface.queue,
            pool,
            passes,
            slots,
        };
        if let Err(error) = unsafe { renderer.prepare_slots(types, &plan) } {
            unsafe { renderer.destroy() };
            return Err(error);
        }
        Ok(renderer)
    }

    unsafe fn prepare_slots(
        &mut self,
        memory: &[vk::MemoryType],
        plan: &ImagePlan,
    ) -> VkResult<()> {
        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(SLOT_COUNT as u32);
        let mut commands = [vk::CommandBuffer::null(); SLOT_COUNT];
        unsafe {
            (self.device.fp_v1_0().allocate_command_buffers)(
                self.device.handle(),
                &alloc,
                commands.as_mut_ptr(),
            )
            .result()?;
        }
        for command in commands {
            let images = unsafe { SlotImages::new(&self.device, memory, plan)? };
            let targets = images.targets();
            let prepared = unsafe { self.passes.prepare_slot(&self.device, &targets, command) };
            let bindings = match prepared {
                Ok(bindings) => bindings,
                Err(error) => {
                    unsafe { images.destroy(&self.device) };
                    return Err(error);
                }
            };
            self.slots.push(Slot {
                command,
                frontend_image: images.frontend_image(),
                bindings,
                images,
            });
        }
        Ok(())
    }

    pub fn frame(&self, index: u32, mask: u32) -> Option<(vk::CommandBuffer, &VulkanImage)> {
        let slot = self.slots.get(slot_index(index, mask)?)?;
        Some((slot.command, &slot.frontend_image))
    }

    #[doc = "# Safety"]
    #[doc = "Pass the original, still-live interface. The frontend must make no further submissions"]
    #[doc = "using these slots, and all prior uses must be ordered on the borrowed queue. If the"]
    #[doc = "context has gone away, drop the renderer instead: drop does not call Vulkan."]
    pub unsafe fn retire(self, iface: &VulkanInterface) {
        if !is_vulkan_v5(iface) || iface.device != self.device.handle() || iface.queue != self.queue
        {
            return;
        }
        let (Some(lock), Some(unlock)) = (iface.lock_queue, iface.unlock_queue) else {
            return;
        };
        let idle = unsafe {
            lock(iface.handle);
            let result = self.device.queue_wait_idle(self.queue);
            unlock(iface.handle);
            result
        };
        if matches!(idle, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST)) {
            unsafe { self.destroy() };
        }
    }

    unsafe fn destroy(self) {
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            for slot in self.slots.into_iter().rev() {
                slot.bindings.destroy(&self.device);
                slot.images.destroy(&self.device);
            }
            self.passes.destroy(&self.device);
        }
    }
}
