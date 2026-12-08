static void record_copy(VkCommandBuffer cmd, VkBuffer buffer, const struct retro_vulkan_image *image, unsigned width, unsigned height)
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
        .imageExtent = {width, height, 1},
    };
    vkCmdCopyImageToBuffer(cmd, view->image, copy_layout, buffer, 1, &region);
    barrier.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    barrier.dstAccessMask = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
    barrier.oldLayout = copy_layout;
    barrier.newLayout = image->image_layout;
    VkBufferMemoryBarrier host_read = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_HOST_READ_BIT, .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .buffer = buffer, .size = (VkDeviceSize)width * height * 4,
    };
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT | VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_HOST_BIT,
                         0, 0, NULL, 1, &host_read, 1, &barrier);
    VK(vkEndCommandBuffer(cmd));
}
