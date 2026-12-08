use ash::{Device, prelude::VkResult, vk};
pub(super) const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

#[derive(Default)]
pub(crate) struct OwnedImage {
    pub(crate) handle: vk::Image,
    pub(crate) view: vk::ImageView,
    memory: vk::DeviceMemory,
}

impl OwnedImage {
    pub(crate) fn view_info(&self) -> vk::ImageViewCreateInfo<'static> {
        vk::ImageViewCreateInfo::default()
            .image(self.handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(FORMAT)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })
    }

    pub(crate) unsafe fn allocate(
        &mut self,
        device: &Device,
        memory_types: &[vk::MemoryType],
        info: &vk::ImageCreateInfo<'_>,
    ) -> VkResult<()> {
        use vk::MemoryPropertyFlags as Property;

        self.handle = unsafe { device.create_image(info, None)? };
        let requirements = unsafe { device.get_image_memory_requirements(self.handle) };
        let excluded =
            Property::LAZILY_ALLOCATED | Property::PROTECTED | Property::DEVICE_COHERENT_AMD;
        let index = memory_types
            .iter()
            .enumerate()
            .find_map(|(i, ty)| {
                (requirements.memory_type_bits & (1 << i) != 0
                    && ty.property_flags.contains(Property::DEVICE_LOCAL)
                    && !ty.property_flags.intersects(excluded))
                .then_some(i as u32)
            })
            .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(self.handle);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(index)
            .push_next(&mut dedicated);
        self.memory = unsafe { device.allocate_memory(&alloc, None)? };
        unsafe { device.bind_image_memory(self.handle, self.memory, 0)? };
        self.view = unsafe { device.create_image_view(&self.view_info(), None)? };
        Ok(())
    }

    pub(crate) unsafe fn destroy(self, device: &Device) {
        unsafe {
            if self.view != vk::ImageView::null() {
                device.destroy_image_view(self.view, None);
            }
            if self.handle != vk::Image::null() {
                device.destroy_image(self.handle, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                device.free_memory(self.memory, None);
            }
        }
    }
}
