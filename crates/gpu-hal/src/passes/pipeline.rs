use std::io::Cursor;

use ash::{Device, vk};

use super::rendering::{Rendering, mappings};
use super::{AREA, FORMAT, Passes, Program, VkResult};

const GENERATE: &[u8] = include_bytes!("../../shaders/generate.comp.spv");
const FULLSCREEN: &[u8] = include_bytes!("../../shaders/fullscreen.vert.spv");
const SWAP: &[u8] = include_bytes!("../../shaders/swap.frag.spv");
const FEEDBACK_INPUT: &[u8] = include_bytes!("../../shaders/feedback_input.frag.spv");
const FEEDBACK_COPY: &[u8] = include_bytes!("../../shaders/feedback_copy.frag.spv");

impl Program {
    unsafe fn create_layout(
        &mut self,
        device: &Device,
        ty: vk::DescriptorType,
        stage: vk::ShaderStageFlags,
    ) -> VkResult<()> {
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(ty)
            .descriptor_count(1)
            .stage_flags(stage)];
        let set_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        self.set_layout = unsafe { device.create_descriptor_set_layout(&set_info, None)? };
        let sets = [self.set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets);
        self.layout = unsafe { device.create_pipeline_layout(&layout_info, None)? };
        Ok(())
    }
}

unsafe fn with_shader<T>(
    device: &Device,
    bytes: &[u8],
    build: impl FnOnce(vk::ShaderModule) -> VkResult<T>,
) -> VkResult<T> {
    let words = ash::util::read_spv(&mut Cursor::new(bytes))
        .map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
    let info = vk::ShaderModuleCreateInfo::default().code(&words);
    let module = unsafe { device.create_shader_module(&info, None)? };
    let result = build(module);
    unsafe { device.destroy_shader_module(module, None) };
    result
}

unsafe fn one_pipeline(
    device: &Device,
    created: Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
) -> VkResult<vk::Pipeline> {
    match created {
        Ok(handles) => Ok(handles[0]),
        Err((partial, error)) => {
            for handle in partial {
                if handle != vk::Pipeline::null() {
                    unsafe { device.destroy_pipeline(handle, None) };
                }
            }
            Err(error)
        }
    }
}

fn stage(
    module: vk::ShaderModule,
    stage: vk::ShaderStageFlags,
) -> vk::PipelineShaderStageCreateInfo<'static> {
    vk::PipelineShaderStageCreateInfo::default()
        .stage(stage)
        .module(module)
        .name(c"main")
}

impl Passes {
    pub(super) unsafe fn create_programs(&mut self, device: &Device) -> VkResult<()> {
        let types = self.descriptor_types();
        unsafe {
            self.generate
                .create_layout(device, types[0], vk::ShaderStageFlags::COMPUTE)?;
            for (draw, ty) in self.draws.iter_mut().zip(&types[1..]) {
                draw.create_layout(device, *ty, vk::ShaderStageFlags::FRAGMENT)?;
            }
        }
        let sampler = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::NEAREST)
            .min_filter(vk::Filter::NEAREST)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        self.sampler = unsafe { device.create_sampler(&sampler, None)? };
        unsafe {
            self.generate.pipeline = with_shader(device, GENERATE, |module| {
                let infos = [vk::ComputePipelineCreateInfo::default()
                    .stage(stage(module, vk::ShaderStageFlags::COMPUTE))
                    .layout(self.generate.layout)];
                one_pipeline(
                    device,
                    device.create_compute_pipelines(vk::PipelineCache::null(), &infos, None),
                )
            })?;
            let feedback = if self.rendering.is_copy() {
                FEEDBACK_COPY
            } else {
                FEEDBACK_INPUT
            };
            with_shader(device, FULLSCREEN, |vertex| {
                for (draw, shader) in [SWAP, feedback].into_iter().enumerate() {
                    self.draws[draw].pipeline = with_shader(device, shader, |fragment| {
                        self.graphics_pipeline(device, draw, vertex, fragment)
                    })?;
                }
                Ok(())
            })
        }
    }

    unsafe fn graphics_pipeline(
        &self,
        device: &Device,
        draw: usize,
        vertex: vk::ShaderModule,
        fragment: vk::ShaderModule,
    ) -> VkResult<vk::Pipeline> {
        let stages = [
            stage(vertex, vk::ShaderStageFlags::VERTEX),
            stage(fragment, vk::ShaderStageFlags::FRAGMENT),
        ];
        let input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
        let viewports = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: AREA.extent.width as f32,
            height: AREA.extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        let scissors = [AREA];
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewports(&viewports)
            .scissors(&scissors);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let write_rgba = vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA);
        let blend_attachments = [write_rgba; 2];
        let local = matches!(self.rendering, Rendering::LocalRead(_));
        let blend = vk::PipelineColorBlendStateCreateInfo::default()
            .attachments(&blend_attachments[..if local { 2 } else { 1 }]);
        let subpass = if matches!(self.rendering, Rendering::Subpass(_)) {
            draw as u32
        } else {
            0
        };
        let mut info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .layout(self.draws[draw].layout)
            .render_pass(self.rendering.render_pass())
            .subpass(subpass);
        let formats = [FORMAT; 2];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let (mut locations, mut indices) = mappings(draw);
        if local {
            info = info
                .push_next(&mut rendering)
                .push_next(&mut locations)
                .push_next(&mut indices);
        }
        unsafe {
            one_pipeline(
                device,
                device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None),
            )
        }
    }
}
