use ash::{Device, prelude::VkResult, vk};

use super::{Targets, Tier};
use rendering::Rendering;

mod pipeline;
mod record;
mod rendering;

const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const AREA: vk::Rect2D = vk::Rect2D {
    offset: vk::Offset2D { x: 0, y: 0 },
    extent: vk::Extent2D {
        width: 4,
        height: 4,
    },
};

#[derive(Default)]
struct Program {
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

pub(crate) struct Passes {
    rendering: Rendering,
    sampler: vk::Sampler,
    generate: Program,
    draws: [Program; 2],
}

#[derive(Default)]
pub(crate) struct SlotBindings {
    pool: vk::DescriptorPool,
    sets: [vk::DescriptorSet; 3],
    framebuffers: [vk::Framebuffer; 2],
}

impl Passes {
    pub(crate) unsafe fn new(
        _instance: &ash::Instance,
        device: &Device,
        tier: Tier,
        gdpa: vk::PFN_vkGetDeviceProcAddr,
    ) -> VkResult<Self> {
        let mut passes = Self {
            rendering: unsafe { Rendering::new(device, tier, gdpa)? },
            sampler: vk::Sampler::null(),
            generate: Program::default(),
            draws: Default::default(),
        };
        if let Err(error) = unsafe { passes.create_programs(device) } {
            unsafe { passes.destroy(device) };
            return Err(error);
        }
        Ok(passes)
    }

    fn descriptor_types(&self) -> [vk::DescriptorType; 3] {
        [
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            if self.rendering.is_copy() {
                vk::DescriptorType::COMBINED_IMAGE_SAMPLER
            } else {
                vk::DescriptorType::INPUT_ATTACHMENT
            },
        ]
    }

    pub(crate) unsafe fn prepare_slot(
        &self,
        device: &Device,
        t: &Targets,
        cmd: vk::CommandBuffer,
    ) -> VkResult<SlotBindings> {
        let mut slot = SlotBindings::default();
        let result = unsafe {
            self.create_bindings(device, t, &mut slot)
                .and_then(|()| self.record(device, t, cmd, &slot))
        };
        if let Err(error) = result {
            unsafe { slot.destroy(device) };
            return Err(error);
        }
        Ok(slot)
    }

    unsafe fn create_bindings(
        &self,
        device: &Device,
        t: &Targets,
        slot: &mut SlotBindings,
    ) -> VkResult<()> {
        let types = self.descriptor_types();
        let sizes = types.map(|ty| vk::DescriptorPoolSize {
            ty,
            descriptor_count: 1,
        });
        let pool = vk::DescriptorPoolCreateInfo::default()
            .max_sets(3)
            .pool_sizes(&sizes);
        slot.pool = unsafe { device.create_descriptor_pool(&pool, None)? };
        let layouts = [
            self.generate.set_layout,
            self.draws[0].set_layout,
            self.draws[1].set_layout,
        ];
        let alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(slot.pool)
            .set_layouts(&layouts);
        let sets = unsafe { device.allocate_descriptor_sets(&alloc)? };
        slot.sets.copy_from_slice(&sets);

        let feedback = if self.rendering.is_copy() {
            vk::DescriptorImageInfo {
                sampler: self.sampler,
                image_view: t.copy_view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            }
        } else {
            vk::DescriptorImageInfo {
                sampler: vk::Sampler::null(),
                image_view: t.intermediate_view,
                image_layout: self.rendering.feedback_layout(),
            }
        };
        let images = [
            vk::DescriptorImageInfo {
                sampler: vk::Sampler::null(),
                image_view: t.generated_view,
                image_layout: vk::ImageLayout::GENERAL,
            },
            vk::DescriptorImageInfo {
                sampler: self.sampler,
                image_view: t.generated_view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            },
            feedback,
        ];
        let writes: [_; 3] = core::array::from_fn(|i| {
            vk::WriteDescriptorSet::default()
                .dst_set(slot.sets[i])
                .dst_binding(0)
                .descriptor_type(types[i])
                .image_info(core::slice::from_ref(&images[i]))
        });
        unsafe {
            device.update_descriptor_sets(&writes, &[]);
            self.rendering
                .create_framebuffers(device, t, &mut slot.framebuffers)
        }
    }

    pub(crate) unsafe fn destroy(self, device: &Device) {
        unsafe {
            for program in self.draws.into_iter().chain([self.generate]) {
                if program.pipeline != vk::Pipeline::null() {
                    device.destroy_pipeline(program.pipeline, None);
                }
                if program.layout != vk::PipelineLayout::null() {
                    device.destroy_pipeline_layout(program.layout, None);
                }
                if program.set_layout != vk::DescriptorSetLayout::null() {
                    device.destroy_descriptor_set_layout(program.set_layout, None);
                }
            }
            if self.sampler != vk::Sampler::null() {
                device.destroy_sampler(self.sampler, None);
            }
            let pass = self.rendering.render_pass();
            if pass != vk::RenderPass::null() {
                device.destroy_render_pass(pass, None);
            }
        }
    }
}

impl SlotBindings {
    pub(crate) unsafe fn destroy(self, device: &Device) {
        unsafe {
            for framebuffer in self.framebuffers {
                if framebuffer != vk::Framebuffer::null() {
                    device.destroy_framebuffer(framebuffer, None);
                }
            }
            if self.pool != vk::DescriptorPool::null() {
                device.destroy_descriptor_pool(self.pool, None);
            }
        }
    }
}
