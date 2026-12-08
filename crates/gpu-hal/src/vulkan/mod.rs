use ash::{Device, Instance, prelude::VkResult, vk};
use core::ffi::{CStr, c_void};
use core::ptr;
use obelisk_abi::vulkan::{INTERFACE_VULKAN, VULKAN_INTERFACE_VERSION, VulkanInterface};

mod image;
mod pipeline;
mod ps1;
pub use ps1::Renderer;

#[cfg(feature = "diagnostic")]
pub mod diagnostic;

const SLOT_COUNT: usize = 8;

pub(crate) fn slot_index(index: u32, mask: u32) -> Option<usize> {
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

pub(crate) unsafe fn borrow_dispatch(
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
