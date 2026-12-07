use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use obelisk_abi::raw::EnvironmentFn;
use obelisk_abi::vulkan::{
    CreateDeviceWrapper, GET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_SUPPORT, INTERFACE_VULKAN,
    InterfaceHeader, NEGOTIATION_VERSION, SET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE,
    VulkanContext, VulkanNegotiation, vk,
};

static APPLICATION: LazyLock<vk::ApplicationInfo<'static>> = LazyLock::new(|| {
    vk::ApplicationInfo::default()
        .application_name(c"Obelisk PSX")
        .engine_name(c"Obelisk")
        .api_version(vk::API_VERSION_1_1)
});

unsafe extern "C" fn application_info() -> *const vk::ApplicationInfo<'static> {
    &*APPLICATION
}

static V1: VulkanNegotiation = VulkanNegotiation {
    interface_type: INTERFACE_VULKAN,
    interface_version: 1,
    get_application_info: Some(application_info),
    create_device: None,
    destroy_device: Some(destroy_device),
    create_instance: None,
    create_device2: None,
};

static V2: VulkanNegotiation = VulkanNegotiation {
    interface_version: NEGOTIATION_VERSION,
    create_device: Some(decline_v1_device),
    create_device2: Some(create_device2),
    ..V1
};

#[derive(Default)]
struct State {
    registration: u64,
    generation: u64,
    v2: bool,
    creating: bool,
    device: vk::Device,
}

impl State {
    fn invalidate_device(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.device = vk::Device::null();
    }

    fn unregister(&mut self) -> u64 {
        self.invalidate_device();
        self.v2 = false;
        self.registration = self.registration.wrapping_add(1);
        self.registration
    }

    fn begin_device(&mut self) -> Option<u64> {
        self.invalidate_device();
        if !self.v2 || self.creating {
            return None;
        }
        self.creating = true;
        Some(self.generation)
    }

    fn remember(&mut self, generation: u64, device: vk::Device) {
        if self.generation == generation && self.v2 {
            self.device = device;
        }
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn clear() {
    state().unregister();
}

pub(super) fn enabled_for(device: vk::Device) -> bool {
    device != vk::Device::null() && state().device == device
}

unsafe extern "C" fn destroy_device() {
    state().invalidate_device();
}

unsafe extern "C" fn decline_v1_device(
    _: *mut VulkanContext,
    _: vk::Instance,
    _: vk::PhysicalDevice,
    _: vk::SurfaceKHR,
    _: Option<vk::PFN_vkGetInstanceProcAddr>,
    _: *mut *const c_char,
    _: u32,
    _: *mut *const c_char,
    _: u32,
    _: *const vk::PhysicalDeviceFeatures,
) -> bool {
    state().invalidate_device();
    false
}

fn interface(queried: bool, header: InterfaceHeader) -> Option<&'static VulkanNegotiation> {
    if !queried {
        Some(&V1)
    } else if header.interface_type != INTERFACE_VULKAN || header.interface_version == 0 {
        None
    } else if header.interface_version < NEGOTIATION_VERSION {
        Some(&V1)
    } else {
        Some(&V2)
    }
}

pub(super) fn install(env: EnvironmentFn, request_local: bool) {
    let registration = state().unregister();
    let mut header = InterfaceHeader {
        interface_type: INTERFACE_VULKAN,
        interface_version: 0,
    };
    let queried = unsafe {
        env(
            GET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_SUPPORT,
            (&raw mut header).cast(),
        )
    };
    let Some(supported) = interface(queried, header) else {
        return;
    };
    let iface = if request_local { supported } else { &V1 };
    {
        let mut s = state();
        if s.registration != registration {
            return;
        }
        s.v2 = iface.interface_version == NEGOTIATION_VERSION;
    }
    let accepted = unsafe {
        env(
            SET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE,
            ptr::from_ref(iface).cast_mut().cast(),
        )
    };
    if !accepted {
        let mut s = state();
        if s.registration == registration {
            s.unregister();
        }
    }
}

struct Attempt(u64);

impl Attempt {
    fn call<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let current = state().generation == self.0;
        current.then(f)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        state().creating = false;
    }
}

const MAX_GPUS: usize = 32;
const MAX_QUEUE_FAMILIES: usize = 64;
const MAX_EXTENSIONS: u32 = 1024;
const REQUIRED_EXTENSIONS: usize = 4;
const EXTENSIONS: [&CStr; REQUIRED_EXTENSIONS + 1] = [
    vk::KHR_CREATE_RENDERPASS2_NAME,
    vk::KHR_DEPTH_STENCIL_RESOLVE_NAME,
    vk::KHR_DYNAMIC_RENDERING_NAME,
    vk::KHR_DYNAMIC_RENDERING_LOCAL_READ_NAME,
    vk::KHR_PORTABILITY_SUBSET_NAME,
];

fn extension_count(properties: &[vk::ExtensionProperties]) -> Option<usize> {
    let has = |name: &CStr| {
        properties
            .iter()
            .any(|p| p.extension_name_as_c_str().ok() == Some(name))
    };
    EXTENSIONS[..REQUIRED_EXTENSIONS]
        .iter()
        .all(|name| has(name))
        .then(|| REQUIRED_EXTENSIONS + usize::from(has(vk::KHR_PORTABILITY_SUBSET_NAME)))
}

fn local_read_supported(query: impl FnOnce(&mut vk::PhysicalDeviceFeatures2<'_>)) -> bool {
    let mut dynamic = vk::PhysicalDeviceDynamicRenderingFeatures::default();
    let mut local = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default();
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut dynamic)
        .push_next(&mut local);
    query(&mut features);
    dynamic.dynamic_rendering == vk::TRUE && local.dynamic_rendering_local_read == vk::TRUE
}

fn queue_families(
    properties: &[vk::QueueFamilyProperties],
    mut presents: impl FnMut(u32) -> Option<bool>,
) -> Option<[u32; 2]> {
    let mut graphics = None;
    let mut presentation = None;
    for (i, family) in properties.iter().enumerate() {
        if family.queue_count == 0 {
            continue;
        }
        let index = i as u32;
        let renders = family
            .queue_flags
            .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE);
        let present = presents(index)?;
        if renders && present {
            return Some([index, index]);
        }
        if renders {
            graphics.get_or_insert(index);
        }
        if present {
            presentation.get_or_insert(index);
        }
    }
    Some([graphics?, presentation?])
}

struct Queries {
    enumerate_gpus: Option<vk::PFN_vkEnumeratePhysicalDevices>,
    properties: vk::PFN_vkGetPhysicalDeviceProperties,
    extensions: vk::PFN_vkEnumerateDeviceExtensionProperties,
    features: vk::PFN_vkGetPhysicalDeviceFeatures2,
    families: vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties,
    surface_support: Option<vk::PFN_vkGetPhysicalDeviceSurfaceSupportKHR>,
    get_queue: vk::PFN_vkGetDeviceQueue,
}

impl Queries {
    fn load(
        attempt: &Attempt,
        gipa: vk::PFN_vkGetInstanceProcAddr,
        instance: vk::Instance,
        enumerate: bool,
        has_surface: bool,
    ) -> Option<Self> {
        let lookup = |name: &CStr| {
            attempt
                .call(|| unsafe { gipa(instance, name.as_ptr()) })
                .flatten()
        };
        macro_rules! proc {
            ($name:expr, $ty:ident) => {{
                let address = lookup($name)?;
                unsafe { core::mem::transmute::<unsafe extern "system" fn(), vk::$ty>(address) }
            }};
        }
        Some(Self {
            enumerate_gpus: if enumerate {
                Some(proc!(
                    c"vkEnumeratePhysicalDevices",
                    PFN_vkEnumeratePhysicalDevices
                ))
            } else {
                None
            },
            properties: proc!(
                c"vkGetPhysicalDeviceProperties",
                PFN_vkGetPhysicalDeviceProperties
            ),
            extensions: proc!(
                c"vkEnumerateDeviceExtensionProperties",
                PFN_vkEnumerateDeviceExtensionProperties
            ),
            features: proc!(
                c"vkGetPhysicalDeviceFeatures2",
                PFN_vkGetPhysicalDeviceFeatures2
            ),
            families: proc!(
                c"vkGetPhysicalDeviceQueueFamilyProperties",
                PFN_vkGetPhysicalDeviceQueueFamilyProperties
            ),
            surface_support: if has_surface {
                Some(proc!(
                    c"vkGetPhysicalDeviceSurfaceSupportKHR",
                    PFN_vkGetPhysicalDeviceSurfaceSupportKHR
                ))
            } else {
                None
            },
            get_queue: proc!(c"vkGetDeviceQueue", PFN_vkGetDeviceQueue),
        })
    }

    fn extension_count(&self, attempt: &Attempt, gpu: vk::PhysicalDevice) -> Option<usize> {
        let enumerate = |n: &mut u32, out| {
            attempt.call(|| unsafe { (self.extensions)(gpu, ptr::null(), n, out) })
        };
        let mut count = 0;
        if enumerate(&mut count, ptr::null_mut())? != vk::Result::SUCCESS
            || !(1..=MAX_EXTENSIONS).contains(&count)
        {
            return None;
        }
        let mut list = Vec::new();
        list.try_reserve_exact(count as usize).ok()?;
        list.resize_with(count as usize, vk::ExtensionProperties::default);
        if enumerate(&mut count, list.as_mut_ptr())? != vk::Result::SUCCESS {
            return None;
        }
        extension_count(list.get(..count as usize)?)
    }

    fn candidate(
        &self,
        attempt: &Attempt,
        gpu: vk::PhysicalDevice,
        surface: vk::SurfaceKHR,
    ) -> Option<Plan> {
        if gpu == vk::PhysicalDevice::null() {
            return None;
        }
        let mut properties = vk::PhysicalDeviceProperties::default();
        attempt.call(|| unsafe { (self.properties)(gpu, &mut properties) })?;
        if vk::api_version_variant(properties.api_version) != 0
            || properties.api_version < vk::API_VERSION_1_1
        {
            return None;
        }
        let extension_count = self.extension_count(attempt, gpu)?;
        let supported = attempt
            .call(|| local_read_supported(|features| unsafe { (self.features)(gpu, features) }))?;
        if !supported {
            return None;
        }
        let mut families = [vk::QueueFamilyProperties::default(); MAX_QUEUE_FAMILIES];
        let mut count = families.len() as u32;
        attempt.call(|| unsafe { (self.families)(gpu, &mut count, families.as_mut_ptr()) })?;
        let families = queue_families(families.get(..count as usize)?, |index| {
            let Some(support) = self.surface_support else {
                return Some(true);
            };
            let mut supported = vk::FALSE;
            let result =
                attempt.call(|| unsafe { support(gpu, index, surface, &mut supported) })?;
            (result == vk::Result::SUCCESS).then_some(supported == vk::TRUE)
        })?;
        Some(Plan {
            gpu,
            families,
            extension_count,
        })
    }

    fn select(
        &self,
        attempt: &Attempt,
        instance: vk::Instance,
        gpu: vk::PhysicalDevice,
        surface: vk::SurfaceKHR,
    ) -> Option<Plan> {
        if gpu != vk::PhysicalDevice::null() {
            return self.candidate(attempt, gpu, surface);
        }
        let enumerate = self.enumerate_gpus?;
        let mut devices = [vk::PhysicalDevice::null(); MAX_GPUS];
        let mut count = devices.len() as u32;
        let result =
            attempt.call(|| unsafe { enumerate(instance, &mut count, devices.as_mut_ptr()) })?;
        if !matches!(result, vk::Result::SUCCESS | vk::Result::INCOMPLETE) {
            return None;
        }
        devices
            .get(..count as usize)?
            .iter()
            .find_map(|&gpu| self.candidate(attempt, gpu, surface))
    }
}

struct Plan {
    gpu: vk::PhysicalDevice,
    families: [u32; 2],
    extension_count: usize,
}

impl Plan {
    fn with_create_info<T>(&self, f: impl FnOnce(&vk::DeviceCreateInfo<'_>) -> T) -> T {
        let names = EXTENSIONS.map(CStr::as_ptr);
        let priority = [1.0];
        let queues = self.families.map(|index| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(index)
                .queue_priorities(&priority)
        });
        let count = 1 + usize::from(self.families[0] != self.families[1]);
        let mut dynamic =
            vk::PhysicalDeviceDynamicRenderingFeatures::default().dynamic_rendering(true);
        let mut local = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default()
            .dynamic_rendering_local_read(true);
        let info = vk::DeviceCreateInfo::default()
            .enabled_extension_names(&names[..self.extension_count])
            .queue_create_infos(&queues[..count])
            .push_next(&mut dynamic)
            .push_next(&mut local);
        f(&info)
    }
}

unsafe extern "C" fn create_device2(
    context: *mut VulkanContext,
    instance: vk::Instance,
    gpu: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
    gipa: Option<vk::PFN_vkGetInstanceProcAddr>,
    wrapper: Option<CreateDeviceWrapper>,
    opaque: *mut c_void,
) -> bool {
    let Some(attempt) = state().begin_device().map(Attempt) else {
        return false;
    };
    let (Some(gipa), Some(wrapper)) = (gipa, wrapper) else {
        return false;
    };
    if context.is_null() || !context.is_aligned() || instance == vk::Instance::null() {
        return false;
    }
    let Some(queries) = Queries::load(
        &attempt,
        gipa,
        instance,
        gpu == vk::PhysicalDevice::null(),
        surface != vk::SurfaceKHR::null(),
    ) else {
        return false;
    };
    let Some(plan) = queries.select(&attempt, instance, gpu, surface) else {
        return false;
    };
    let Some(device) =
        plan.with_create_info(|info| attempt.call(|| unsafe { wrapper(plan.gpu, opaque, info) }))
    else {
        return false;
    };
    if device == vk::Device::null() {
        return false;
    }
    let get_queue = |family| {
        let mut queue = vk::Queue::null();
        unsafe { (queries.get_queue)(device, family, 0, &mut queue) };
        queue
    };
    let [graphics, presentation] = plan.families;
    let queue = get_queue(graphics);
    let presentation_queue = if graphics == presentation {
        queue
    } else {
        get_queue(presentation)
    };
    unsafe {
        context.write(VulkanContext {
            gpu: plan.gpu,
            device,
            queue,
            queue_family_index: graphics,
            presentation_queue,
            presentation_queue_family_index: presentation,
        });
    }
    if queue != vk::Queue::null() && presentation_queue != vk::Queue::null() {
        state().remember(attempt.0, device);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use vk::Handle;

    #[test]
    fn version_query_respects_old_frontends_and_explicit_rejection() {
        let version = |queried, n| {
            interface(
                queried,
                InterfaceHeader {
                    interface_type: INTERFACE_VULKAN,
                    interface_version: n,
                },
            )
            .map(|iface| iface.interface_version)
        };
        assert_eq!(version(false, 2), Some(1));
        assert_eq!(version(true, 0), None);
        assert_eq!(version(true, 1), Some(1));
        assert_eq!(version(true, 7), Some(2));
    }

    #[test]
    fn every_device_extension_dependency_is_required_on_the_1_1_route() {
        let properties = EXTENSIONS.map(|name| {
            vk::ExtensionProperties::default()
                .extension_name(name)
                .unwrap()
        });
        assert_eq!(extension_count(&properties[..4]), Some(4));
        assert_eq!(extension_count(&properties), Some(5));
        for missing in 0..REQUIRED_EXTENSIONS {
            let mut incomplete = properties;
            incomplete[missing] = vk::ExtensionProperties::default();
            assert_eq!(extension_count(&incomplete), None);
        }
    }

    unsafe fn feature<T: vk::TaggedStructure>(mut next: *const c_void) -> *const T {
        while let Some(base) = unsafe { next.cast::<vk::BaseInStructure<'_>>().as_ref() } {
            if base.s_type == T::STRUCTURE_TYPE {
                return next.cast();
            }
            next = base.p_next.cast();
        }
        panic!("missing feature in Vulkan chain");
    }

    #[test]
    fn local_read_requires_both_queried_bits_and_requests_both_on_the_device() {
        type Dynamic = vk::PhysicalDeviceDynamicRenderingFeatures<'static>;
        type Local = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR<'static>;
        for dynamic in [vk::FALSE, vk::TRUE] {
            for local in [vk::FALSE, vk::TRUE] {
                let supported = local_read_supported(|features| unsafe {
                    let draw = feature::<Dynamic>(features.p_next).cast_mut();
                    let read = feature::<Local>(features.p_next).cast_mut();
                    (*draw).dynamic_rendering = dynamic;
                    (*read).dynamic_rendering_local_read = local;
                });
                assert_eq!(supported, dynamic == vk::TRUE && local == vk::TRUE);
            }
        }
        let plan = Plan {
            gpu: vk::PhysicalDevice::null(),
            families: [0, 1],
            extension_count: REQUIRED_EXTENSIONS,
        };
        plan.with_create_info(|info| unsafe {
            assert_eq!(
                (*feature::<Dynamic>(info.p_next)).dynamic_rendering,
                vk::TRUE
            );
            assert_eq!(
                (*feature::<Local>(info.p_next)).dynamic_rendering_local_read,
                vk::TRUE
            );
            assert!(info.p_enabled_features.is_null());
            assert_eq!(info.queue_create_info_count, 2);
            assert_eq!(info.enabled_extension_count, REQUIRED_EXTENSIONS as u32);
        });
    }

    #[test]
    fn queue_selection_prefers_a_shared_queue_and_can_split_only_presentation() {
        let both = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
        let families = [
            (both, 0),
            (vk::QueueFlags::COMPUTE, 1),
            (both, 1),
            (both, 1),
        ]
        .map(|(flags, n)| {
            vk::QueueFamilyProperties::default()
                .queue_flags(flags)
                .queue_count(n)
        });
        assert_eq!(
            queue_families(&families, |i| Some(i == 1 || i == 3)),
            Some([3, 3])
        );
        assert_eq!(queue_families(&families, |i| Some(i == 1)), Some([2, 1]));
        assert_eq!(queue_families(&families, |_| Some(true)), Some([2, 2]));
        assert_eq!(queue_families(&families, |_| Some(false)), None);
        assert_eq!(queue_families(&families[..2], |_| Some(true)), None);
    }

    #[test]
    fn stale_or_nested_creation_cannot_restore_a_device_witness() {
        let mut s = State {
            v2: true,
            ..State::default()
        };
        let device = vk::Device::from_raw(17);
        let old = s.begin_device().unwrap();
        assert!(s.begin_device().is_none());
        s.remember(old, device);
        assert_eq!(s.device, vk::Device::null());
        s.creating = false;
        let current = s.begin_device().unwrap();
        s.remember(current, device);
        assert_eq!(s.device, device);
        s.unregister();
        s.remember(current, device);
        assert_eq!(s.device, vk::Device::null());
        assert!(s.begin_device().is_none());
    }
}
