use ash::{Device, prelude::VkResult, vk};
use std::io::Cursor;

pub(crate) unsafe fn with_shader<T>(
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

pub(crate) unsafe fn one_pipeline(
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

pub(crate) fn stage(
    module: vk::ShaderModule,
    stage: vk::ShaderStageFlags,
) -> vk::PipelineShaderStageCreateInfo<'static> {
    vk::PipelineShaderStageCreateInfo::default()
        .stage(stage)
        .module(module)
        .name(c"main")
}
