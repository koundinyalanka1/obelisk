use core::ffi::{CStr, c_void};

use ash::{Device, khr, vk};

use super::{AREA, FORMAT, Targets, Tier, VkResult};

pub(super) enum Rendering {
    LocalRead(LocalRead),
    Subpass(vk::RenderPass),
    Copy(vk::RenderPass),
}

pub(super) struct LocalRead {
    render: khr::dynamic_rendering::DeviceFn,
    map: khr::dynamic_rendering_local_read::DeviceFn,
}

pub(super) fn mappings(
    draw: usize,
) -> (
    vk::RenderingAttachmentLocationInfoKHR<'static>,
    vk::RenderingInputAttachmentIndexInfoKHR<'static>,
) {
    const U: u32 = vk::ATTACHMENT_UNUSED;
    const LOCATIONS: [&[u32]; 2] = [&[0, U], &[U, 0]];
    const INPUTS: [&[u32]; 2] = [&[U, U], &[0, U]];
    (
        vk::RenderingAttachmentLocationInfoKHR::default()
            .color_attachment_locations(LOCATIONS[draw]),
        vk::RenderingInputAttachmentIndexInfoKHR::default()
            .color_attachment_input_indices(INPUTS[draw]),
    )
}

impl LocalRead {
    unsafe fn load(device: &Device, gdpa: vk::PFN_vkGetDeviceProcAddr) -> VkResult<Self> {
        let mut complete = true;
        let mut resolve = |name: &CStr| match unsafe { gdpa(device.handle(), name.as_ptr()) } {
            Some(f) => f as *const c_void,
            None => {
                complete = false;
                core::ptr::null()
            }
        };
        let render = khr::dynamic_rendering::DeviceFn::load(&mut resolve);
        let map = khr::dynamic_rendering_local_read::DeviceFn::load(resolve);
        if !complete {
            return Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT);
        }
        Ok(Self { render, map })
    }

    pub(super) unsafe fn begin(&self, cmd: vk::CommandBuffer, t: &Targets) {
        let attachments = [
            vk::RenderingAttachmentInfo::default()
                .image_view(t.intermediate_view)
                .image_layout(vk::ImageLayout::RENDERING_LOCAL_READ_KHR)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::DONT_CARE),
            vk::RenderingAttachmentInfo::default()
                .image_view(t.output_view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE),
        ];
        let info = vk::RenderingInfo::default()
            .render_area(AREA)
            .layer_count(1)
            .color_attachments(&attachments);
        unsafe { (self.render.cmd_begin_rendering_khr)(cmd, &info) };
    }

    pub(super) unsafe fn set_mappings(&self, cmd: vk::CommandBuffer, draw: usize) {
        let (locations, indices) = mappings(draw);
        unsafe {
            (self.map.cmd_set_rendering_attachment_locations_khr)(cmd, &locations);
            (self.map.cmd_set_rendering_input_attachment_indices_khr)(cmd, &indices);
        }
    }

    pub(super) unsafe fn end(&self, cmd: vk::CommandBuffer) {
        unsafe { (self.render.cmd_end_rendering_khr)(cmd) };
    }
}

impl Rendering {
    pub(super) unsafe fn new(
        device: &Device,
        tier: Tier,
        gdpa: vk::PFN_vkGetDeviceProcAddr,
    ) -> VkResult<Self> {
        match tier {
            Tier::LocalRead => unsafe { LocalRead::load(device, gdpa).map(Self::LocalRead) },
            Tier::Subpass => unsafe { create_subpass_pair(device).map(Self::Subpass) },
            Tier::Copy => unsafe { create_single_pass(device).map(Self::Copy) },
        }
    }

    pub(super) fn is_copy(&self) -> bool {
        matches!(self, Self::Copy(_))
    }

    pub(super) fn render_pass(&self) -> vk::RenderPass {
        match self {
            Self::LocalRead(_) => vk::RenderPass::null(),
            Self::Subpass(pass) | Self::Copy(pass) => *pass,
        }
    }

    pub(super) fn intermediate_layout(&self) -> vk::ImageLayout {
        match self {
            Self::LocalRead(_) => vk::ImageLayout::RENDERING_LOCAL_READ_KHR,
            _ => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }
    }

    pub(super) fn feedback_layout(&self) -> vk::ImageLayout {
        match self {
            Self::LocalRead(_) => vk::ImageLayout::RENDERING_LOCAL_READ_KHR,
            _ => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }

    pub(super) unsafe fn create_framebuffers(
        &self,
        device: &Device,
        t: &Targets,
        framebuffers: &mut [vk::Framebuffer; 2],
    ) -> VkResult<()> {
        let create = |attachments: &[vk::ImageView]| {
            let info = vk::FramebufferCreateInfo::default()
                .render_pass(self.render_pass())
                .attachments(attachments)
                .width(AREA.extent.width)
                .height(AREA.extent.height)
                .layers(1);
            unsafe { device.create_framebuffer(&info, None) }
        };
        match self {
            Self::LocalRead(_) => (),
            Self::Subpass(_) => framebuffers[0] = create(&[t.intermediate_view, t.output_view])?,
            Self::Copy(_) => {
                framebuffers[0] = create(&[t.intermediate_view])?;
                framebuffers[1] = create(&[t.output_view])?;
            }
        }
        Ok(())
    }
}

fn color_attachment() -> vk::AttachmentDescription {
    vk::AttachmentDescription::default()
        .format(FORMAT)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::DONT_CARE)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
}

fn color_reference(attachment: u32) -> vk::AttachmentReference {
    vk::AttachmentReference {
        attachment,
        layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    }
}

unsafe fn create_subpass_pair(device: &Device) -> VkResult<vk::RenderPass> {
    let input_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
    let attachments = [
        color_attachment()
            .store_op(vk::AttachmentStoreOp::DONT_CARE)
            .final_layout(input_layout),
        color_attachment(),
    ];
    let first_output = [color_reference(0)];
    let second_output = [color_reference(1)];
    let input = [vk::AttachmentReference {
        attachment: 0,
        layout: input_layout,
    }];
    let subpass =
        vk::SubpassDescription::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS);
    let subpasses = [
        subpass.color_attachments(&first_output),
        subpass
            .input_attachments(&input)
            .color_attachments(&second_output),
    ];
    let dependency = [vk::SubpassDependency::default()
        .src_subpass(0)
        .dst_subpass(1)
        .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(
            vk::PipelineStageFlags::FRAGMENT_SHADER
                | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        )
        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dst_access_mask(
            vk::AccessFlags::INPUT_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        )
        .dependency_flags(vk::DependencyFlags::BY_REGION)];
    let info = vk::RenderPassCreateInfo::default()
        .attachments(&attachments)
        .subpasses(&subpasses)
        .dependencies(&dependency);
    unsafe { device.create_render_pass(&info, None) }
}

unsafe fn create_single_pass(device: &Device) -> VkResult<vk::RenderPass> {
    let attachments = [color_attachment()];
    let output = [color_reference(0)];
    let subpasses = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&output)];
    let info = vk::RenderPassCreateInfo::default()
        .attachments(&attachments)
        .subpasses(&subpasses);
    unsafe { device.create_render_pass(&info, None) }
}
