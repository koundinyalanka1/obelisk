use core::ffi::{CStr, c_void};
use core::ptr;

use ash::{Device, Instance, prelude::VkResult, vk};
use obelisk_abi::vulkan::{
    INTERFACE_VULKAN, VULKAN_INTERFACE_VERSION, VulkanImage, VulkanInterface,
};

mod passes;
mod resources;

use resources::{ImagePlan, SlotImages};

const SLOT_COUNT: usize = 8;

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

fn slot_index(index: u32, mask: u32) -> Option<usize> {
    let bit = 1u32.checked_shl(index)?;
    if mask & bit == 0 || mask.count_ones() > SLOT_COUNT as u32 {
        return None;
    }
    Some((mask & (bit - 1)).count_ones() as usize)
}

fn address(function: vk::PFN_vkVoidFunction) -> *const c_void {
    function.map_or(ptr::null(), |f| f as *const c_void)
}

fn is_vulkan_v5(iface: &VulkanInterface) -> bool {
    iface.interface_type == INTERFACE_VULKAN && iface.interface_version == VULKAN_INTERFACE_VERSION
}

unsafe fn borrow_dispatch(
    iface: &VulkanInterface,
) -> VkResult<(Instance, Device, vk::PFN_vkGetDeviceProcAddr)> {
    if !is_vulkan_v5(iface) {
        return Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER);
    }
    if iface.instance == vk::Instance::null()
        || iface.gpu == vk::PhysicalDevice::null()
        || iface.device == vk::Device::null()
        || iface.queue == vk::Queue::null()
        || iface.get_sync_index.is_none()
        || iface.get_sync_index_mask.is_none()
        || iface.wait_sync_index.is_none()
        || iface.set_command_buffers.is_none()
        || iface.set_image.is_none()
        || iface.lock_queue.is_none()
        || iface.unlock_queue.is_none()
    {
        return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
    }
    let gipa = iface
        .get_instance_proc_addr
        .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
    let gdpa = iface
        .get_device_proc_addr
        .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
    let instance_proc = |name: &CStr| address(unsafe { gipa(iface.instance, name.as_ptr()) });
    let device_proc = |name: &CStr| address(unsafe { gdpa(iface.device, name.as_ptr()) });
    let mut complete = true;
    let instance_1_0 = ash::InstanceFnV1_0::load(|name| {
        let addr = instance_proc(name);
        complete &= !addr.is_null();
        addr
    });
    let device_1_0 = ash::DeviceFnV1_0::load(|name| {
        let addr = device_proc(name);
        complete &= !addr.is_null();
        addr
    });
    if !complete {
        return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
    }
    let instance = Instance::from_parts_1_3(
        iface.instance,
        instance_1_0,
        ash::InstanceFnV1_1::load(instance_proc),
        ash::InstanceFnV1_3::load(instance_proc),
    );
    let device = Device::from_parts_1_3(
        iface.device,
        device_1_0,
        ash::DeviceFnV1_1::load(device_proc),
        ash::DeviceFnV1_2::load(device_proc),
        ash::DeviceFnV1_3::load(device_proc),
    );
    Ok((instance, device, gdpa))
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

#[cfg(test)]
mod tests {
    use super::slot_index;

    #[test]
    fn sparse_indices_have_dense_distinct_slots() {
        let indices = [0, 2, 5, 11, 16, 19, 25, 31];
        let mask = indices.iter().fold(0u32, |mask, &i| mask | (1 << i));
        for index in 0..32 {
            assert_eq!(
                slot_index(index, mask),
                indices.iter().position(|&i| i == index)
            );
        }
    }

    #[test]
    fn rank_uses_the_current_mask_including_bit_31() {
        assert_eq!(slot_index(31, 1 << 31), Some(0));
        assert_eq!(slot_index(31, (1 << 31) | 1), Some(1));
        assert_eq!(slot_index(7, 0xff), Some(7));
    }

    #[test]
    fn invalid_masks_and_indices_do_not_alias_a_slot() {
        for index in [0, 1, 31, 32, u32::MAX] {
            assert_eq!(slot_index(index, 0), None);
            assert_eq!(slot_index(index, u32::MAX), None);
        }
        assert_eq!(slot_index(0, 0x1ff), None);
        assert_eq!(slot_index(8, 0x1ff), None);
        assert_eq!(slot_index(32, 1), None);
        assert_eq!(slot_index(u32::MAX, 1 << 31), None);
    }
}
