use obelisk_abi::vulkan::{INTERFACE_VULKAN, VulkanNegotiation, vk};
use std::sync::LazyLock;

static APPLICATION: LazyLock<vk::ApplicationInfo<'static>> = LazyLock::new(|| {
    vk::ApplicationInfo::default()
        .application_name(c"Obelisk PSX")
        .engine_name(c"Obelisk")
        .api_version(vk::API_VERSION_1_1)
});

unsafe extern "C" fn application_info() -> *const vk::ApplicationInfo<'static> {
    &*APPLICATION
}

pub(super) static V1: VulkanNegotiation = VulkanNegotiation {
    interface_type: INTERFACE_VULKAN,
    interface_version: 1,
    get_application_info: Some(application_info),
    create_device: None,
    destroy_device: None,
    create_instance: None,
    create_device2: None,
};
