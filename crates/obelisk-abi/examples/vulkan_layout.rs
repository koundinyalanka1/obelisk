use core::mem::{align_of, offset_of, size_of};
use obelisk_abi::vulkan::{
    HwRenderCallback, InterfaceHeader, Variable, VulkanContext, VulkanImage, VulkanInterface,
    VulkanNegotiation,
};

macro_rules! layout {
    ($name:literal, $ty:ty, $($field:ident),+ $(,)?) => {{
        print!("{} {} {}", $name, size_of::<$ty>(), align_of::<$ty>());
        $(print!(" {}", offset_of!($ty, $field));)+
        println!();
    }};
}

fn main() {
    layout!(
        "retro_hw_render_callback",
        HwRenderCallback,
        context_type,
        context_reset,
        get_current_framebuffer,
        get_proc_address,
        depth,
        stencil,
        bottom_left_origin,
        version_major,
        version_minor,
        cache_context,
        context_destroy,
        debug_context,
    );
    layout!(
        "retro_hw_render_interface",
        InterfaceHeader,
        interface_type,
        interface_version,
    );
    layout!(
        "retro_hw_render_context_negotiation_interface",
        InterfaceHeader,
        interface_type,
        interface_version,
    );
    layout!(
        "retro_vulkan_context",
        VulkanContext,
        gpu,
        device,
        queue,
        queue_family_index,
        presentation_queue,
        presentation_queue_family_index,
    );
    layout!(
        "retro_vulkan_image",
        VulkanImage,
        image_view,
        image_layout,
        create_info,
    );
    layout!(
        "retro_hw_render_context_negotiation_interface_vulkan",
        VulkanNegotiation,
        interface_type,
        interface_version,
        get_application_info,
        create_device,
        destroy_device,
        create_instance,
        create_device2,
    );
    layout!(
        "retro_hw_render_interface_vulkan",
        VulkanInterface,
        interface_type,
        interface_version,
        handle,
        instance,
        gpu,
        device,
        get_device_proc_addr,
        get_instance_proc_addr,
        queue,
        queue_index,
        set_image,
        get_sync_index,
        get_sync_index_mask,
        set_command_buffers,
        wait_sync_index,
        lock_queue,
        unlock_queue,
        set_signal_semaphore,
    );
    layout!("retro_variable", Variable, key, value);
}
