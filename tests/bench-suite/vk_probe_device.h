#ifndef VK_KHR_dynamic_rendering_local_read
#error "Need Vulkan-Headers with VK_KHR_dynamic_rendering_local_read; set C_INCLUDE_PATH to the include directory"
#endif

static const char layer_name[] = "VK_LAYER_KHRONOS_validation";
static atomic_uint validation_errors;
static unsigned device_index;
static struct {
    VkInstance instance;
    VkDebugUtilsMessengerEXT messenger;
    VkPhysicalDevice physical;
    VkPhysicalDeviceProperties properties;
    VkDevice device;
    VkQueue queue;
    uint32_t family;
    bool local_supported, local_enabled, refuse_wrapper, wrapped;
    retro_vulkan_destroy_device_t release_auxiliary;
} gpu;

static VKAPI_ATTR VkBool32 VKAPI_CALL validation(VkDebugUtilsMessageSeverityFlagBitsEXT severity,
        VkDebugUtilsMessageTypeFlagsEXT type, const VkDebugUtilsMessengerCallbackDataEXT *data, void *opaque)
{
    (void)type;
    (void)opaque;
    if (severity & VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT)
        atomic_fetch_add(&validation_errors, 1);
    fprintf(stderr, "Vulkan validation [%s]: %s\n", data->pMessageIdName ? data->pMessageIdName : "loader",
            data->pMessage ? data->pMessage : "(no message)");
    return VK_FALSE;
}

static bool has_name(uint32_t count, const char *const *names, const char *name)
{
    for (uint32_t i = 0; i < count; i++)
        if (strcmp(names[i], name) == 0)
            return true;
    return false;
}

static bool has_extension(uint32_t count, const VkExtensionProperties *props, const char *name)
{
    for (uint32_t i = 0; i < count; i++)
        if (strcmp(props[i].extensionName, name) == 0)
            return true;
    return false;
}

static bool instance_extension(const char *layer, const char *name)
{
    uint32_t n;
    VK(vkEnumerateInstanceExtensionProperties(layer, &n, NULL));
    VkExtensionProperties *props = array(n, sizeof(*props));
    VK(vkEnumerateInstanceExtensionProperties(layer, &n, props));
    bool found = has_extension(n, props, name);
    free(props);
    return found;
}

static void require_validation(void)
{
    uint32_t n;
    VK(vkEnumerateInstanceLayerProperties(&n, NULL));
    VkLayerProperties *props = array(n, sizeof(*props));
    VK(vkEnumerateInstanceLayerProperties(&n, props));
    bool found = false;
    for (uint32_t i = 0; i < n; i++) {
        if (strcmp(props[i].layerName, layer_name) == 0) {
            uint32_t version = props[i].specVersion;
            printf("Required layer: %s %u.%u.%u; enabling synchronization validation\n", layer_name,
                   VK_API_VERSION_MAJOR(version), VK_API_VERSION_MINOR(version), VK_API_VERSION_PATCH(version));
            found = true;
            break;
        }
    }
    free(props);
    if (!found)
        die("missing %s (check VK_LAYER_PATH)", layer_name);
    if (!instance_extension(NULL, VK_EXT_DEBUG_UTILS_EXTENSION_NAME) && !instance_extension(layer_name, VK_EXT_DEBUG_UTILS_EXTENSION_NAME))
        die("missing %s", VK_EXT_DEBUG_UTILS_EXTENSION_NAME);
    if (!instance_extension(layer_name, VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME) &&
        !instance_extension(NULL, VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME))
        die("missing %s required for synchronization validation", VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME);
}

static VkInstance create_instance(void *opaque, const VkInstanceCreateInfo *request)
{
    CHECK(opaque == &gpu && !gpu.instance && request && request->sType == VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO);
    CHECK(request->pApplicationInfo && request->pApplicationInfo->sType == VK_STRUCTURE_TYPE_APPLICATION_INFO);
    VkApplicationInfo app = *request->pApplicationInfo;
    if (app.apiVersion < VK_API_VERSION_1_1)
        app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo info = *request;
    info.pApplicationInfo = &app;
    const char **layers = array((size_t)info.enabledLayerCount + 1, sizeof(*layers));
    const char **extensions = array((size_t)info.enabledExtensionCount + 2, sizeof(*extensions));
    for (uint32_t i = 0; i < info.enabledLayerCount; i++)
        layers[i] = info.ppEnabledLayerNames[i];
    for (uint32_t i = 0; i < info.enabledExtensionCount; i++)
        extensions[i] = info.ppEnabledExtensionNames[i];
    if (!has_name(info.enabledLayerCount, layers, layer_name))
        layers[info.enabledLayerCount++] = layer_name;
    const char *required[] = {VK_EXT_DEBUG_UTILS_EXTENSION_NAME, VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME};
    for (size_t i = 0; i < COUNT(required); i++)
        if (!has_name(info.enabledExtensionCount, extensions, required[i]))
            extensions[info.enabledExtensionCount++] = required[i];
    info.ppEnabledLayerNames = layers;
    info.ppEnabledExtensionNames = extensions;
    const VkValidationFeatureEnableEXT sync = VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT;
    VkValidationFeaturesEXT features = {
        .sType = VK_STRUCTURE_TYPE_VALIDATION_FEATURES_EXT, .pNext = info.pNext,
        .enabledValidationFeatureCount = 1, .pEnabledValidationFeatures = &sync,
    };
    VkDebugUtilsMessengerCreateInfoEXT debug = {
        .sType = VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT, .pNext = &features,
        .messageSeverity = VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT | VK_DEBUG_UTILS_MESSAGE_SEVERITY_WARNING_BIT_EXT,
        .messageType = VK_DEBUG_UTILS_MESSAGE_TYPE_GENERAL_BIT_EXT | VK_DEBUG_UTILS_MESSAGE_TYPE_VALIDATION_BIT_EXT |
                       VK_DEBUG_UTILS_MESSAGE_TYPE_PERFORMANCE_BIT_EXT,
        .pfnUserCallback = validation,
    };
    info.pNext = &debug;
    VK(vkCreateInstance(&info, NULL, &gpu.instance));
    free(layers);
    free(extensions);
    PFN_vkCreateDebugUtilsMessengerEXT install = (PFN_vkCreateDebugUtilsMessengerEXT)
        vkGetInstanceProcAddr(gpu.instance, "vkCreateDebugUtilsMessengerEXT");
    CHECK(install);
    debug.pNext = NULL;
    VK(install(gpu.instance, &debug, NULL, &gpu.messenger));
    return gpu.instance;
}

static const char *const local_extensions[] = {
    VK_KHR_CREATE_RENDERPASS_2_EXTENSION_NAME, VK_KHR_DEPTH_STENCIL_RESOLVE_EXTENSION_NAME,
    VK_KHR_DYNAMIC_RENDERING_EXTENSION_NAME, VK_KHR_DYNAMIC_RENDERING_LOCAL_READ_EXTENSION_NAME,
};

static void inspect_physical(void)
{
    uint32_t n;
    VK(vkEnumeratePhysicalDevices(gpu.instance, &n, NULL));
    if (device_index >= n)
        die("physical device %u unavailable (%u enumerated); check VK_DRIVER_FILES / VK_ICD_FILENAMES", device_index, n);
    VkPhysicalDevice *devices = array(n, sizeof(*devices));
    VK(vkEnumeratePhysicalDevices(gpu.instance, &n, devices));
    gpu.physical = devices[device_index];
    free(devices);
    vkGetPhysicalDeviceProperties(gpu.physical, &gpu.properties);
    const VkPhysicalDeviceProperties *p = &gpu.properties;
    VK(vkEnumerateDeviceExtensionProperties(gpu.physical, NULL, &n, NULL));
    VkExtensionProperties *extensions = array(n, sizeof(*extensions));
    VK(vkEnumerateDeviceExtensionProperties(gpu.physical, NULL, &n, extensions));
    const char *missing = NULL;
    for (size_t i = 0; i < COUNT(local_extensions); i++) {
        if (!has_extension(n, extensions, local_extensions[i])) {
            missing = local_extensions[i];
            break;
        }
    }
    bool driver_info = p->apiVersion >= VK_API_VERSION_1_2 || has_extension(n, extensions, VK_KHR_DRIVER_PROPERTIES_EXTENSION_NAME);
    free(extensions);
    if (VK_API_VERSION_VARIANT(p->apiVersion) || p->apiVersion < VK_API_VERSION_1_1)
        missing = "Vulkan 1.1";
    if (!missing) {
        VkPhysicalDeviceDynamicRenderingLocalReadFeaturesKHR feedback = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_LOCAL_READ_FEATURES_KHR,
        };
        VkPhysicalDeviceDynamicRenderingFeatures dynamic = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES, .pNext = &feedback,
        };
        VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &dynamic};
        vkGetPhysicalDeviceFeatures2(gpu.physical, &features);
        if (!dynamic.dynamicRendering)
            missing = "dynamicRendering feature";
        else if (!feedback.dynamicRenderingLocalRead)
            missing = "dynamicRenderingLocalRead feature";
    }
    gpu.local_supported = !missing;
    printf("%s: device[%u]=%s vendor=%04x device=%04x type=%u Vulkan=%u.%u.%u driverVersion=0x%08x",
           scenario, device_index, p->deviceName, p->vendorID, p->deviceID, (unsigned)p->deviceType,
           VK_API_VERSION_MAJOR(p->apiVersion), VK_API_VERSION_MINOR(p->apiVersion), VK_API_VERSION_PATCH(p->apiVersion), p->driverVersion);
    if (driver_info) {
        VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
        VkPhysicalDeviceProperties2 properties = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver};
        vkGetPhysicalDeviceProperties2(gpu.physical, &properties);
        printf(" driver=%s (%s)", driver.driverName, driver.driverInfo);
    }
    printf(" T1 Vulkan-1.1-KHR=%s", gpu.local_supported ? "eligible" : "ineligible");
    if (missing)
        printf(" (missing %s; core promotion alone is insufficient)", missing);
    putchar('\n');
}

static VkDevice create_device(VkPhysicalDevice physical, void *opaque, const VkDeviceCreateInfo *info)
{
    CHECK(opaque == &gpu && physical == gpu.physical && !gpu.device);
    CHECK(info && info->sType == VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO && info->queueCreateInfoCount && info->pQueueCreateInfos);
    gpu.wrapped = true;
    if (gpu.refuse_wrapper)
        return VK_NULL_HANDLE;
    VK(vkCreateDevice(physical, info, NULL, &gpu.device));
    bool dynamic = false, local = false;
    for (const VkBaseInStructure *f = info->pNext; f; f = f->pNext) {
        if (f->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES)
            dynamic = ((const VkPhysicalDeviceDynamicRenderingFeatures *)f)->dynamicRendering;
        if (f->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES)
            dynamic = ((const VkPhysicalDeviceVulkan13Features *)f)->dynamicRendering;
        if (f->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_LOCAL_READ_FEATURES_KHR)
            local = ((const VkPhysicalDeviceDynamicRenderingLocalReadFeaturesKHR *)f)->dynamicRenderingLocalRead;
#ifdef VK_VERSION_1_4
        if (f->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_4_FEATURES)
            local = ((const VkPhysicalDeviceVulkan14Features *)f)->dynamicRenderingLocalRead;
#endif
    }
    gpu.local_enabled = gpu.local_supported && dynamic && local;
    for (size_t i = 0; i < COUNT(local_extensions); i++)
        if (!has_name(info->enabledExtensionCount, info->ppEnabledExtensionNames, local_extensions[i]))
            gpu.local_enabled = false;
    return gpu.device;
}

static void select_queue(const struct retro_vulkan_context *negotiated)
{
    uint32_t n;
    vkGetPhysicalDeviceQueueFamilyProperties(gpu.physical, &n, NULL);
    VkQueueFamilyProperties *props = array(n, sizeof(*props));
    vkGetPhysicalDeviceQueueFamilyProperties(gpu.physical, &n, props);
    const VkQueueFlags flags = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
    for (gpu.family = 0; gpu.family < n; gpu.family++)
        if ((!negotiated || gpu.family == negotiated->queue_family_index) && props[gpu.family].queueCount &&
            (props[gpu.family].queueFlags & flags) == flags)
            break;
    free(props);
    if (gpu.family == n)
        die("no eligible graphics + compute queue on the selected device");
    if (negotiated) {
        CHECK(gpu.wrapped && gpu.device && negotiated->device == gpu.device && negotiated->gpu == gpu.physical && negotiated->queue);
        gpu.queue = negotiated->queue;
    } else {
        CHECK(!gpu.device && !gpu.local_enabled);
        float priority = 1.0f;
        VkDeviceQueueCreateInfo queue = {
            .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = gpu.family,
            .queueCount = 1, .pQueuePriorities = &priority,
        };
        VkDeviceCreateInfo info = {
            .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue,
        };
        VK(vkCreateDevice(gpu.physical, &info, NULL, &gpu.device));
        vkGetDeviceQueue(gpu.device, gpu.family, 0, &gpu.queue);
        CHECK(gpu.queue);
    }
}

static void open_device(const struct retro_hw_render_context_negotiation_interface_vulkan *neg, bool refuse_wrapper)
{
    gpu = (__typeof__(gpu)){.refuse_wrapper = refuse_wrapper};
    VkApplicationInfo defaults = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "Obelisk Vulkan test", .apiVersion = VK_API_VERSION_1_1,
    };
    const VkApplicationInfo *app = &defaults;
    bool v2 = neg && neg->interface_version >= 2;
    if (neg) {
        CHECK(neg->get_application_info && (!v2 || neg->create_device2));
        app = neg->get_application_info();
        CHECK(app && app->sType == VK_STRUCTURE_TYPE_APPLICATION_INFO);
    }
    if (v2 && neg->create_instance) {
        VkInstance instance = neg->create_instance(vkGetInstanceProcAddr, app, create_instance, &gpu);
        CHECK(gpu.instance && instance == gpu.instance);
        gpu.release_auxiliary = neg->destroy_device;
    } else {
        VkInstanceCreateInfo info = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = app};
        create_instance(&gpu, &info);
    }
    inspect_physical();
    struct retro_vulkan_context context = {0};
    bool negotiated = v2 && neg->create_device2(&context, gpu.instance, gpu.physical, VK_NULL_HANDLE,
                                                vkGetInstanceProcAddr, create_device, &gpu);
    CHECK(!negotiated || !refuse_wrapper);
    if (negotiated)
        gpu.release_auxiliary = neg->destroy_device;
    select_queue(negotiated ? &context : NULL);
    printf("%s: device=%s family=%u v2-wrapper=%s local-read-enabled=%s\n", scenario,
           negotiated ? "v2" : "frontend default", gpu.family, gpu.wrapped ? (refuse_wrapper ? "refused" : "used") : "not called",
           gpu.local_enabled ? "yes" : "no");
}

static void close_device(void)
{
    VK(vkDeviceWaitIdle(gpu.device));
    if (gpu.release_auxiliary)
        gpu.release_auxiliary();
    vkDestroyDevice(gpu.device, NULL);
    PFN_vkDestroyDebugUtilsMessengerEXT remove = (PFN_vkDestroyDebugUtilsMessengerEXT)
        vkGetInstanceProcAddr(gpu.instance, "vkDestroyDebugUtilsMessengerEXT");
    CHECK(remove);
    remove(gpu.instance, gpu.messenger, NULL);
    vkDestroyInstance(gpu.instance, NULL);
    if (atomic_load(&validation_errors))
        die("%u Vulkan validation error(s)", atomic_load(&validation_errors));
    gpu = (__typeof__(gpu)){0};
}
