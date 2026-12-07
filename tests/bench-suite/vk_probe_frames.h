enum frame_kind { NO_IMAGE, SOFTWARE, HARDWARE };
enum { SIDE = 4, PIXEL_BYTES = 4, FRAME_BYTES = SIDE * SIDE * PIXEL_BYTES };
static uint8_t software_rgba[SIDE][SIDE][PIXEL_BYTES];
static bool have_software_frame;

struct slot {
    VkBuffer buffer;
    VkDeviceMemory memory;
    VkCommandBuffer copy;
    VkFence fence;
    VkImage presented;
    uint32_t mip, layer;
    uint8_t *mapped;
    bool coherent, pending;
    unsigned frame_number;
};

static struct {
    struct retro_hw_render_interface_vulkan iface;
    struct slot slots[32];
    VkCommandPool pool;
    uint32_t mask, index;
    unsigned mask_queries, submitted, checked;
    bool live, hw_accepted, ready;
} display;

static struct {
    enum frame_kind kind;
    bool inside_run, got_index, waited, video_called;
    const struct retro_vulkan_image *image;
    VkCommandBuffer *commands;
    uint32_t command_count;
    VkSemaphore signal;
} frame;

static pthread_mutex_t queue_mutex = PTHREAD_MUTEX_INITIALIZER;

static void staging_memory(struct slot *slot)
{
    VkBufferCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = FRAME_BYTES,
        .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT, .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    VK(vkCreateBuffer(gpu.device, &info, NULL, &slot->buffer));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(gpu.device, slot->buffer, &req);
    VkPhysicalDeviceMemoryProperties mem;
    vkGetPhysicalDeviceMemoryProperties(gpu.physical, &mem);
    uint32_t best = UINT32_MAX;
    for (uint32_t i = 0; i < mem.memoryTypeCount; i++) {
        VkMemoryPropertyFlags flags = mem.memoryTypes[i].propertyFlags;
        if ((req.memoryTypeBits & (UINT32_C(1) << i)) && (flags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
            best = i;
            if (flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)
                break;
        }
    }
    if (best == UINT32_MAX)
        die("no host-visible memory for the transfer-destination staging buffer");
    slot->coherent = (mem.memoryTypes[best].propertyFlags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) != 0;
    VkMemoryAllocateInfo alloc = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size, .memoryTypeIndex = best,
    };
    VK(vkAllocateMemory(gpu.device, &alloc, NULL, &slot->memory));
    VK(vkBindBufferMemory(gpu.device, slot->buffer, slot->memory, 0));
    void *mapped = NULL;
    VK(vkMapMemory(gpu.device, slot->memory, 0, VK_WHOLE_SIZE, 0, &mapped));
    slot->mapped = mapped;
}

static VkMappedMemoryRange entire_allocation(const struct slot *slot)
{
    return (VkMappedMemoryRange){.sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, .memory = slot->memory, .size = VK_WHOLE_SIZE};
}

static void finish_slot(unsigned index)
{
    struct slot *slot = &display.slots[index];
    if (!slot->pending)
        return;
    VK(vkWaitForFences(gpu.device, 1, &slot->fence, VK_TRUE, UINT64_C(30000000000)));
    if (!slot->coherent) {
        VkMappedMemoryRange range = entire_allocation(slot);
        VK(vkInvalidateMappedMemoryRanges(gpu.device, 1, &range));
    }
    CHECK(have_software_frame);
    for (unsigned y = 0; y < SIDE; y++) {
        for (unsigned x = 0; x < SIDE; x++) {
            const uint8_t *want = software_rgba[y][x];
            const uint8_t *got = slot->mapped + (y * SIDE + x) * PIXEL_BYTES;
            if (memcmp(got, want, PIXEL_BYTES))
                die("frame %u, sync index %u, pixel (%u,%u): RGBA %u,%u,%u,%u; software %u,%u,%u,%u",
                    slot->frame_number, index, x, y, got[0], got[1], got[2], got[3], want[0], want[1], want[2], want[3]);
        }
    }
    slot->pending = false;
    display.checked++;
}

static void drain(void)
{
    for (unsigned i = 0; i < COUNT(display.slots); i++)
        finish_slot(i);
    CHECK(display.checked == display.submitted);
}

static void lock_queue(void *handle)
{
    CHECK(handle == &display && pthread_mutex_lock(&queue_mutex) == 0);
}

static void unlock_queue(void *handle)
{
    CHECK(handle == &display && pthread_mutex_unlock(&queue_mutex) == 0);
}

static uint32_t get_sync_index_mask(void *handle)
{
    CHECK(handle == &display && display.live && display.mask);
    display.mask_queries++;
    return display.mask;
}

static uint32_t get_sync_index(void *handle)
{
    CHECK(handle == &display && display.live && (display.mask & (UINT32_C(1) << display.index)));
    if (frame.inside_run)
        frame.got_index = true;
    return display.index;
}

static void wait_sync_index(void *handle)
{
    CHECK(handle == &display && display.live);
    if (frame.inside_run) {
        CHECK(!frame.video_called && !frame.commands && !frame.image);
        frame.waited = true;
    }
    finish_slot(display.index);
}

static void set_commands(void *handle, uint32_t n, const VkCommandBuffer *cmd)
{
    CHECK(handle == &display && display.live && frame.inside_run && frame.kind == HARDWARE && frame.got_index && frame.waited);
    CHECK(!frame.video_called && !frame.commands && n && n < UINT32_MAX && cmd);
    frame.commands = array((size_t)n + 1, sizeof(*cmd));
    for (uint32_t i = 0; i < n; i++) {
        CHECK(cmd[i]);
        frame.commands[i] = cmd[i];
    }
    frame.command_count = n;
}

static void set_image(void *handle, const struct retro_vulkan_image *image, uint32_t n,
                      const VkSemaphore *semaphores, uint32_t family)
{
    CHECK(handle == &display && display.live && frame.inside_run && frame.kind == HARDWARE && frame.got_index && frame.waited);
    CHECK(!frame.video_called && !frame.image && image && image->image_view && (!n || semaphores));
    CHECK(family == VK_QUEUE_FAMILY_IGNORED || family == gpu.family);
    frame.image = image;
}

static void set_signal(void *handle, VkSemaphore semaphore)
{
    CHECK(handle == &display && display.live && frame.inside_run && !frame.video_called);
    frame.signal = semaphore;
}

static void create_display(uint32_t mask, bool bad_version)
{
    CHECK(mask && !display.live && display.hw_accepted);
    display = (__typeof__(display)){
        .iface = {
            .interface_type = RETRO_HW_RENDER_INTERFACE_VULKAN,
            .interface_version = bad_version ? 4 : RETRO_HW_RENDER_INTERFACE_VULKAN_VERSION,
            .handle = &display, .instance = gpu.instance, .gpu = gpu.physical, .device = gpu.device,
            .get_device_proc_addr = vkGetDeviceProcAddr, .get_instance_proc_addr = vkGetInstanceProcAddr,
            .queue = gpu.queue, .queue_index = gpu.family, .set_image = set_image,
            .get_sync_index = get_sync_index, .get_sync_index_mask = get_sync_index_mask, .set_command_buffers = set_commands,
            .wait_sync_index = wait_sync_index, .lock_queue = lock_queue, .unlock_queue = unlock_queue,
            .set_signal_semaphore = set_signal,
        },
        .mask = mask, .live = true, .hw_accepted = true,
    };
    VkCommandPoolCreateInfo pool = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        .queueFamilyIndex = gpu.family,
    };
    VK(vkCreateCommandPool(gpu.device, &pool, NULL, &display.pool));
    for (uint32_t i = 0; i < COUNT(display.slots); i++) {
        if (!(mask & (UINT32_C(1) << i)))
            continue;
        display.index = i;
        struct slot *slot = &display.slots[i];
        staging_memory(slot);
        VkCommandBufferAllocateInfo alloc = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = display.pool,
            .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1,
        };
        VK(vkAllocateCommandBuffers(gpu.device, &alloc, &slot->copy));
        VkFenceCreateInfo fence = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        VK(vkCreateFence(gpu.device, &fence, NULL, &slot->fence));
    }
}

static void destroy_display(void)
{
    CHECK(display.live && display.submitted == display.checked);
    display.live = false;
    for (unsigned i = 0; i < COUNT(display.slots); i++) {
        struct slot *slot = &display.slots[i];
        if (!slot->buffer)
            continue;
        vkDestroyFence(gpu.device, slot->fence, NULL);
        vkUnmapMemory(gpu.device, slot->memory);
        vkDestroyBuffer(gpu.device, slot->buffer, NULL);
        vkFreeMemory(gpu.device, slot->memory, NULL);
    }
    vkDestroyCommandPool(gpu.device, display.pool, NULL);
    display = (__typeof__(display)){.hw_accepted = true};
}

static void record_copy(VkCommandBuffer cmd, VkBuffer buffer, const struct retro_vulkan_image *image)
{
    const VkImageViewCreateInfo *view = &image->create_info;
    CHECK(view->sType == VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO && view->image && view->viewType == VK_IMAGE_VIEW_TYPE_2D);
    CHECK(view->format == VK_FORMAT_R8G8B8A8_UNORM && view->subresourceRange.aspectMask == VK_IMAGE_ASPECT_COLOR_BIT);
    CHECK((view->components.r == VK_COMPONENT_SWIZZLE_IDENTITY || view->components.r == VK_COMPONENT_SWIZZLE_R) &&
          (view->components.g == VK_COMPONENT_SWIZZLE_IDENTITY || view->components.g == VK_COMPONENT_SWIZZLE_G) &&
          (view->components.b == VK_COMPONENT_SWIZZLE_IDENTITY || view->components.b == VK_COMPONENT_SWIZZLE_B) &&
          (view->components.a == VK_COMPONENT_SWIZZLE_IDENTITY || view->components.a == VK_COMPONENT_SWIZZLE_A));
    CHECK(image->image_layout == VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL || image->image_layout == VK_IMAGE_LAYOUT_GENERAL);
    VkImageLayout copy_layout = image->image_layout == VK_IMAGE_LAYOUT_GENERAL ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
    VK(vkResetCommandBuffer(cmd, 0));
    VK(vkBeginCommandBuffer(cmd, &begin));
    VkImageMemoryBarrier barrier = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_READ_BIT,
        .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT, .oldLayout = image->image_layout, .newLayout = copy_layout,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .image = view->image, .subresourceRange = view->subresourceRange,
    };
    barrier.subresourceRange.levelCount = 1;
    barrier.subresourceRange.layerCount = 1;
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         0, 0, NULL, 0, NULL, 1, &barrier);
    VkBufferImageCopy region = {
        .imageSubresource = {.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT, .mipLevel = view->subresourceRange.baseMipLevel,
                             .baseArrayLayer = view->subresourceRange.baseArrayLayer, .layerCount = 1},
        .imageExtent = {SIDE, SIDE, 1},
    };
    vkCmdCopyImageToBuffer(cmd, view->image, copy_layout, buffer, 1, &region);
    barrier.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    barrier.dstAccessMask = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
    barrier.oldLayout = copy_layout;
    barrier.newLayout = image->image_layout;
    VkBufferMemoryBarrier host_read = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_HOST_READ_BIT, .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .buffer = buffer, .size = FRAME_BYTES,
    };
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT | VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_HOST_BIT,
                         0, 0, NULL, 1, &host_read, 1, &barrier);
    VK(vkEndCommandBuffer(cmd));
}

static void RETRO_CALLCONV video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    CHECK(frame.inside_run && !frame.video_called);
    frame.video_called = true;
    if (frame.kind == NO_IMAGE) {
        CHECK(!data && !frame.commands && !frame.image);
        return;
    }
    CHECK(width == SIDE && height == SIDE);
    if (frame.kind == SOFTWARE) {
        CHECK(!display.hw_accepted && data && data != RETRO_HW_FRAME_BUFFER_VALID && pitch == SIDE * PIXEL_BYTES);
        for (unsigned y = 0; y < SIDE; y++) {
            for (unsigned x = 0; x < SIDE; x++) {
                uint32_t pixel;
                memcpy(&pixel, (const uint8_t *)data + y * pitch + x * PIXEL_BYTES, sizeof(pixel));
                CHECK((pixel & 0xffffffu) == ((x * 85u << 16) | (y * 85u << 8) | 51u));
                const uint8_t rgba[PIXEL_BYTES] = {(uint8_t)(pixel >> 16), (uint8_t)(pixel >> 8), (uint8_t)pixel, 255};
                if (have_software_frame)
                    CHECK(memcmp(software_rgba[y][x], rgba, sizeof(rgba)) == 0);
                else
                    memcpy(software_rgba[y][x], rgba, sizeof(rgba));
            }
        }
        have_software_frame = true;
        return;
    }
    CHECK(data == RETRO_HW_FRAME_BUFFER_VALID && display.hw_accepted && display.live && display.ready);
    CHECK(frame.got_index && frame.waited && frame.commands && frame.image && frame.command_count);
    struct slot *slot = &display.slots[display.index];
    CHECK(slot->mapped && !slot->pending);
    const VkImageViewCreateInfo *view = &frame.image->create_info;
    slot->presented = view->image;
    slot->mip = view->subresourceRange.baseMipLevel;
    slot->layer = view->subresourceRange.baseArrayLayer;
    for (unsigned i = 0; i < COUNT(display.slots); i++) {
        const struct slot *other = &display.slots[i];
        if (other->pending && other->presented == slot->presented && other->mip == slot->mip && other->layer == slot->layer)
            die("sync index %u overwrote the image still owned by sync index %u", display.index, i);
    }
    memset(slot->mapped, 0xa5, FRAME_BYTES);
    if (!slot->coherent) {
        VkMappedMemoryRange range = entire_allocation(slot);
        VK(vkFlushMappedMemoryRanges(gpu.device, 1, &range));
    }
    record_copy(slot->copy, slot->buffer, frame.image);
    frame.commands[frame.command_count] = slot->copy;
    VkSubmitInfo submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = frame.command_count + 1, .pCommandBuffers = frame.commands,
        .signalSemaphoreCount = frame.signal ? 1 : 0, .pSignalSemaphores = frame.signal ? &frame.signal : NULL,
    };
    VK(vkResetFences(gpu.device, 1, &slot->fence));
    lock_queue(&display);
    VK(vkQueueSubmit(gpu.queue, 1, &submit, slot->fence));
    unlock_queue(&display);
    slot->frame_number = ++display.submitted;
    slot->pending = true;
    free(frame.commands);
    frame.commands = NULL;
    frame.image = NULL;
}

static void run_frame(enum frame_kind kind, uint32_t index)
{
    CHECK(!frame.inside_run && !frame.commands && !frame.image);
    if (display.live) {
        CHECK(index < COUNT(display.slots) && (display.mask & (UINT32_C(1) << index)));
        display.index = index;
    }
    frame = (__typeof__(frame)){.kind = kind, .inside_run = true};
    core.retro_run();
    frame.inside_run = false;
    CHECK(!frame.commands && !frame.image && (kind == NO_IMAGE || frame.video_called));
    if (atomic_load(&validation_errors))
        die("%u Vulkan validation error(s)", atomic_load(&validation_errors));
}
