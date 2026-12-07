use ash::{Device, Instance, prelude::VkResult, vk};
use obelisk_abi::vulkan::VulkanImage;

use crate::{Targets, Tier};

const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const SIDE: u32 = 4;

type ImageInfo = vk::ImageCreateInfo<'static>;

pub(super) struct ImagePlan {
    generated: ImageInfo,
    intermediate: ImageInfo,
    output: ImageInfo,
    copy: Option<ImageInfo>,
}

impl ImagePlan {
    pub(super) fn new(tier: Tier) -> Self {
        use vk::ImageUsageFlags as Usage;

        let base = ImageInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FORMAT)
            .extent(vk::Extent3D {
                width: SIDE,
                height: SIDE,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let feedback = match tier {
            Tier::LocalRead | Tier::Subpass => Usage::INPUT_ATTACHMENT,
            Tier::Copy => Usage::TRANSFER_SRC,
        };
        Self {
            generated: base.usage(Usage::STORAGE | Usage::SAMPLED),
            intermediate: base.usage(Usage::COLOR_ATTACHMENT | feedback),
            output: base
                .flags(vk::ImageCreateFlags::MUTABLE_FORMAT)
                .usage(Usage::COLOR_ATTACHMENT | Usage::SAMPLED | Usage::TRANSFER_SRC),
            copy: (tier == Tier::Copy).then(|| base.usage(Usage::TRANSFER_DST | Usage::SAMPLED)),
        }
    }

    pub(super) unsafe fn validate(
        &self,
        instance: &Instance,
        gpu: vk::PhysicalDevice,
    ) -> VkResult<()> {
        use vk::FormatFeatureFlags as Feature;

        let features = unsafe { instance.get_physical_device_format_properties(gpu, FORMAT) };
        let mut required = Feature::STORAGE_IMAGE
            | Feature::SAMPLED_IMAGE
            | Feature::SAMPLED_IMAGE_FILTER_LINEAR
            | Feature::COLOR_ATTACHMENT
            | Feature::TRANSFER_SRC;
        if self.copy.is_some() {
            required |= Feature::TRANSFER_DST;
        }
        if !features.optimal_tiling_features.contains(required) {
            return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
        }
        for info in [
            Some(&self.generated),
            Some(&self.intermediate),
            Some(&self.output),
            self.copy.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let limits = unsafe {
                instance.get_physical_device_image_format_properties(
                    gpu,
                    info.format,
                    info.image_type,
                    info.tiling,
                    info.usage,
                    info.flags,
                )?
            };
            if limits.max_extent.width < info.extent.width
                || limits.max_extent.height < info.extent.height
                || limits.max_extent.depth < info.extent.depth
                || limits.max_mip_levels < info.mip_levels
                || limits.max_array_layers < info.array_layers
                || limits.max_resource_size < u64::from(SIDE * SIDE * 4)
                || !limits.sample_counts.contains(info.samples)
            {
                return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct OwnedImage {
    handle: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
}

impl OwnedImage {
    fn view_info(&self) -> vk::ImageViewCreateInfo<'static> {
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

    unsafe fn allocate(
        &mut self,
        device: &Device,
        memory_types: &[vk::MemoryType],
        info: &ImageInfo,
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

    unsafe fn destroy(self, device: &Device) {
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

#[derive(Default)]
pub(super) struct SlotImages {
    generated: OwnedImage,
    intermediate: OwnedImage,
    output: OwnedImage,
    copy: OwnedImage,
}

impl SlotImages {
    pub(super) unsafe fn new(
        device: &Device,
        memory_types: &[vk::MemoryType],
        plan: &ImagePlan,
    ) -> VkResult<Self> {
        let mut images = Self::default();
        let result = [
            (&mut images.generated, Some(&plan.generated)),
            (&mut images.intermediate, Some(&plan.intermediate)),
            (&mut images.output, Some(&plan.output)),
            (&mut images.copy, plan.copy.as_ref()),
        ]
        .into_iter()
        .try_for_each(|(image, info)| match info {
            Some(info) => unsafe { image.allocate(device, memory_types, info) },
            None => Ok(()),
        });
        if let Err(error) = result {
            unsafe { images.destroy(device) };
            return Err(error);
        }
        Ok(images)
    }

    pub(super) fn targets(&self) -> Targets {
        Targets {
            generated: self.generated.handle,
            generated_view: self.generated.view,
            intermediate: self.intermediate.handle,
            intermediate_view: self.intermediate.view,
            output: self.output.handle,
            output_view: self.output.view,
            copy: self.copy.handle,
            copy_view: self.copy.view,
        }
    }

    pub(super) fn frontend_image(&self) -> VulkanImage {
        VulkanImage {
            image_view: self.output.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            create_info: self.output.view_info(),
        }
    }

    pub(super) unsafe fn destroy(self, device: &Device) {
        unsafe {
            self.copy.destroy(device);
            self.output.destroy(device);
            self.intermediate.destroy(device);
            self.generated.destroy(device);
        }
    }
}
