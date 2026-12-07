use ash::{Device, vk};
use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};

use super::rendering::Rendering;
use super::{AREA, Passes, Program, SlotBindings, Targets, VkResult};

const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

fn barrier(
    image: vk::Image,
    old: Layout,
    new: Layout,
    source: Access,
    destination: Access,
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_access_mask(source)
        .dst_access_mask(destination)
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(COLOR_RANGE)
}

unsafe fn sync_images(
    device: &Device,
    cmd: vk::CommandBuffer,
    source: Stage,
    destination: Stage,
    images: &[vk::ImageMemoryBarrier<'_>],
) {
    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            source,
            destination,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            images,
        );
    }
}

impl Program {
    unsafe fn bind(
        &self,
        device: &Device,
        cmd: vk::CommandBuffer,
        point: vk::PipelineBindPoint,
        set: vk::DescriptorSet,
    ) {
        unsafe {
            device.cmd_bind_pipeline(cmd, point, self.pipeline);
            device.cmd_bind_descriptor_sets(cmd, point, self.layout, 0, &[set], &[]);
        }
    }
}

impl Passes {
    pub(super) unsafe fn record(
        &self,
        device: &Device,
        t: &Targets,
        cmd: vk::CommandBuffer,
        slot: &SlotBindings,
    ) -> VkResult<()> {
        unsafe { device.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())? };
        let discard = |image, layout, access| {
            barrier(
                image,
                Layout::UNDEFINED,
                layout,
                Access::MEMORY_WRITE,
                access,
            )
        };
        let initial = [
            discard(t.generated, Layout::GENERAL, Access::SHADER_WRITE),
            discard(
                t.intermediate,
                self.rendering.intermediate_layout(),
                Access::COLOR_ATTACHMENT_WRITE,
            ),
            discard(
                t.output,
                Layout::COLOR_ATTACHMENT_OPTIMAL,
                Access::COLOR_ATTACHMENT_WRITE,
            ),
            discard(t.copy, Layout::TRANSFER_DST_OPTIMAL, Access::TRANSFER_WRITE),
        ];
        let count = if self.rendering.is_copy() { 4 } else { 3 };
        unsafe {
            sync_images(
                device,
                cmd,
                Stage::ALL_COMMANDS,
                Stage::COMPUTE_SHADER | Stage::COLOR_ATTACHMENT_OUTPUT | Stage::TRANSFER,
                &initial[..count],
            );
            self.generate
                .bind(device, cmd, vk::PipelineBindPoint::COMPUTE, slot.sets[0]);
            device.cmd_dispatch(cmd, 1, 1, 1);
            sync_images(
                device,
                cmd,
                Stage::COMPUTE_SHADER,
                Stage::FRAGMENT_SHADER,
                &[barrier(
                    t.generated,
                    Layout::GENERAL,
                    Layout::SHADER_READ_ONLY_OPTIMAL,
                    Access::SHADER_WRITE,
                    Access::SHADER_READ,
                )],
            );
            self.render(device, t, cmd, slot);
            sync_images(
                device,
                cmd,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                Stage::FRAGMENT_SHADER | Stage::TRANSFER,
                &[barrier(
                    t.output,
                    Layout::COLOR_ATTACHMENT_OPTIMAL,
                    Layout::SHADER_READ_ONLY_OPTIMAL,
                    Access::COLOR_ATTACHMENT_WRITE,
                    Access::SHADER_READ | Access::TRANSFER_READ,
                )],
            );
            device.end_command_buffer(cmd)
        }
    }

    unsafe fn render(
        &self,
        device: &Device,
        t: &Targets,
        cmd: vk::CommandBuffer,
        slot: &SlotBindings,
    ) {
        let draw = |i: usize| unsafe {
            self.draws[i].bind(
                device,
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                slot.sets[i + 1],
            );
            if let Rendering::LocalRead(local) = &self.rendering {
                local.set_mappings(cmd, i);
            }
            device.cmd_draw(cmd, 4, 1, 0, 0);
        };
        let begin = |pass, framebuffer| {
            let info = vk::RenderPassBeginInfo::default()
                .render_pass(pass)
                .framebuffer(framebuffer)
                .render_area(AREA);
            unsafe { device.cmd_begin_render_pass(cmd, &info, vk::SubpassContents::INLINE) };
        };
        match &self.rendering {
            Rendering::LocalRead(local) => unsafe {
                local.begin(cmd, t);
                draw(0);
                let dependency = [vk::MemoryBarrier::default()
                    .src_access_mask(Access::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(Access::INPUT_ATTACHMENT_READ)];
                device.cmd_pipeline_barrier(
                    cmd,
                    Stage::COLOR_ATTACHMENT_OUTPUT,
                    Stage::FRAGMENT_SHADER,
                    vk::DependencyFlags::BY_REGION,
                    &dependency,
                    &[],
                    &[],
                );
                draw(1);
                local.end(cmd);
            },
            Rendering::Subpass(pass) => unsafe {
                begin(*pass, slot.framebuffers[0]);
                draw(0);
                device.cmd_next_subpass(cmd, vk::SubpassContents::INLINE);
                draw(1);
                device.cmd_end_render_pass(cmd);
            },
            Rendering::Copy(pass) => unsafe {
                begin(*pass, slot.framebuffers[0]);
                draw(0);
                device.cmd_end_render_pass(cmd);
                copy_intermediate(device, cmd, t);
                begin(*pass, slot.framebuffers[1]);
                draw(1);
                device.cmd_end_render_pass(cmd);
            },
        }
    }
}

unsafe fn copy_intermediate(device: &Device, cmd: vk::CommandBuffer, t: &Targets) {
    let layer = vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1);
    let region = [vk::ImageCopy::default()
        .src_subresource(layer)
        .dst_subresource(layer)
        .extent(vk::Extent3D {
            width: AREA.extent.width,
            height: AREA.extent.height,
            depth: 1,
        })];
    unsafe {
        sync_images(
            device,
            cmd,
            Stage::COLOR_ATTACHMENT_OUTPUT,
            Stage::TRANSFER,
            &[barrier(
                t.intermediate,
                Layout::COLOR_ATTACHMENT_OPTIMAL,
                Layout::TRANSFER_SRC_OPTIMAL,
                Access::COLOR_ATTACHMENT_WRITE,
                Access::TRANSFER_READ,
            )],
        );
        device.cmd_copy_image(
            cmd,
            t.intermediate,
            Layout::TRANSFER_SRC_OPTIMAL,
            t.copy,
            Layout::TRANSFER_DST_OPTIMAL,
            &region,
        );
        sync_images(
            device,
            cmd,
            Stage::TRANSFER,
            Stage::FRAGMENT_SHADER,
            &[barrier(
                t.copy,
                Layout::TRANSFER_DST_OPTIMAL,
                Layout::SHADER_READ_ONLY_OPTIMAL,
                Access::TRANSFER_WRITE,
                Access::SHADER_READ,
            )],
        );
    }
}
