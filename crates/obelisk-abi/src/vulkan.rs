use core::ffi::{c_char, c_int, c_uint, c_void};

pub use ash;
pub use ash::vk;

const EXPERIMENTAL: c_uint = 0x10000;
/// RetroPal extension. Writes version 1 when a continuing session always
/// receives context_destroy while the old Vulkan device can still be read.
pub const GET_CONTROLLED_DESTROY: u32 = 0x4f42_0003;

pub const GET_PREFERRED_HW_RENDER: c_uint = 56;
pub const SET_HW_RENDER: c_uint = 14;
pub const GET_HW_RENDER_INTERFACE: c_uint = 41 | EXPERIMENTAL;
pub const GET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_SUPPORT: c_uint = 73 | EXPERIMENTAL;
pub const SET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE: c_uint = 43 | EXPERIMENTAL;
pub const CONTEXT_VULKAN: c_int = 6;
pub const INTERFACE_VULKAN: c_int = 0;
pub const VULKAN_INTERFACE_VERSION: c_uint = 5;
pub const NEGOTIATION_VERSION: c_uint = 2;
pub const HW_FRAME_BUFFER_VALID: *const c_void = core::ptr::without_provenance(usize::MAX);

pub type ProcAddress = unsafe extern "C" fn();

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct HwRenderCallback {
    pub context_type: c_int,
    pub context_reset: Option<unsafe extern "C" fn()>,
    pub get_current_framebuffer: Option<unsafe extern "C" fn() -> usize>,
    pub get_proc_address: Option<unsafe extern "C" fn(*const c_char) -> Option<ProcAddress>>,
    pub depth: bool,
    pub stencil: bool,
    pub bottom_left_origin: bool,
    pub version_major: c_uint,
    pub version_minor: c_uint,
    pub cache_context: bool,
    pub context_destroy: Option<unsafe extern "C" fn()>,
    pub debug_context: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterfaceHeader {
    pub interface_type: c_int,
    pub interface_version: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VulkanContext {
    pub gpu: vk::PhysicalDevice,
    pub device: vk::Device,
    pub queue: vk::Queue,
    pub queue_family_index: u32,
    pub presentation_queue: vk::Queue,
    pub presentation_queue_family_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VulkanImage {
    pub image_view: vk::ImageView,
    pub image_layout: vk::ImageLayout,
    pub create_info: vk::ImageViewCreateInfo<'static>,
}

pub type CreateDevice = unsafe extern "C" fn(
    context: *mut VulkanContext,
    instance: vk::Instance,
    gpu: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
    get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    required_device_extensions: *mut *const c_char,
    num_required_device_extensions: c_uint,
    required_device_layers: *mut *const c_char,
    num_required_device_layers: c_uint,
    required_features: *const vk::PhysicalDeviceFeatures,
) -> bool;

pub type CreateInstanceWrapper = unsafe extern "C" fn(
    opaque: *mut c_void,
    create_info: *const vk::InstanceCreateInfo<'_>,
) -> vk::Instance;

pub type CreateInstance = unsafe extern "C" fn(
    get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    app: *const vk::ApplicationInfo<'_>,
    create_instance_wrapper: Option<CreateInstanceWrapper>,
    opaque: *mut c_void,
) -> vk::Instance;

pub type CreateDeviceWrapper = unsafe extern "C" fn(
    gpu: vk::PhysicalDevice,
    opaque: *mut c_void,
    create_info: *const vk::DeviceCreateInfo<'_>,
) -> vk::Device;

pub type CreateDevice2 = unsafe extern "C" fn(
    context: *mut VulkanContext,
    instance: vk::Instance,
    gpu: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
    get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    create_device_wrapper: Option<CreateDeviceWrapper>,
    opaque: *mut c_void,
) -> bool;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VulkanNegotiation {
    pub interface_type: c_int,
    pub interface_version: c_uint,
    pub get_application_info: Option<unsafe extern "C" fn() -> *const vk::ApplicationInfo<'static>>,
    pub create_device: Option<CreateDevice>,
    pub destroy_device: Option<unsafe extern "C" fn()>,
    pub create_instance: Option<CreateInstance>,
    pub create_device2: Option<CreateDevice2>,
}

pub type SetImage = unsafe extern "C" fn(
    handle: *mut c_void,
    image: *const VulkanImage,
    num_semaphores: u32,
    semaphores: *const vk::Semaphore,
    src_queue_family: u32,
);

pub type SetCommandBuffers =
    unsafe extern "C" fn(handle: *mut c_void, num_cmd: u32, cmd: *const vk::CommandBuffer);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VulkanInterface {
    pub interface_type: c_int,
    pub interface_version: c_uint,
    pub handle: *mut c_void,
    pub instance: vk::Instance,
    pub gpu: vk::PhysicalDevice,
    pub device: vk::Device,
    pub get_device_proc_addr: Option<vk::PFN_vkGetDeviceProcAddr>,
    pub get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    pub queue: vk::Queue,
    pub queue_index: c_uint,
    pub set_image: Option<SetImage>,
    pub get_sync_index: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_sync_index_mask: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub set_command_buffers: Option<SetCommandBuffers>,
    pub wait_sync_index: Option<unsafe extern "C" fn(*mut c_void)>,
    pub lock_queue: Option<unsafe extern "C" fn(*mut c_void)>,
    pub unlock_queue: Option<unsafe extern "C" fn(*mut c_void)>,
    pub set_signal_semaphore: Option<unsafe extern "C" fn(*mut c_void, vk::Semaphore)>,
}

pub use crate::raw::{GET_VARIABLE, SET_VARIABLES, Variable};

impl VulkanInterface {
    /// Read the versioned frontend interface before accessing its callbacks.
    ///
    /// # Safety
    /// A non-null aligned pointer must name a readable interface header, and a
    /// header advertising Vulkan v5 must prefix a complete live v5 interface.
    pub unsafe fn from_header(base: *const InterfaceHeader) -> Option<Self> {
        if base.is_null() || !base.is_aligned() {
            return None;
        }
        let header = unsafe { base.read() };
        if header.interface_type != INTERFACE_VULKAN
            || header.interface_version != VULKAN_INTERFACE_VERSION
        {
            return None;
        }
        let full = base.cast::<Self>();
        if !full.is_aligned() {
            return None;
        }
        Some(unsafe { full.read() })
    }
}
