use super::{Phase, negotiation, runtime};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use gpu_hal::{Renderer, Tier};
use obelisk_abi::raw::{ENVIRONMENT_SET_MESSAGE, EnvironmentFn, RetroMessage};
use obelisk_abi::vulkan::{
    CONTEXT_VULKAN, GET_HW_RENDER_INTERFACE, GET_PREFERRED_HW_RENDER, GET_VARIABLE,
    HW_FRAME_BUFFER_VALID, HwRenderCallback, INTERFACE_VULKAN, InterfaceHeader, SET_HW_RENDER,
    SET_VARIABLES, VULKAN_INTERFACE_VERSION, Variable, VulkanInterface, vk,
};

const OPTION: &CStr = c"obelisk_vk_feedback";

#[derive(Clone, Copy)]
enum Choice {
    Auto,
    Forced(Tier),
}

impl Choice {
    fn candidates(self, local: bool) -> &'static [Tier] {
        match self {
            Self::Auto if local => &[Tier::LocalRead, Tier::Subpass, Tier::Copy],
            Self::Auto => &[Tier::Subpass, Tier::Copy],
            Self::Forced(Tier::LocalRead) if !local => &[],
            Self::Forced(Tier::LocalRead) => &[Tier::LocalRead],
            Self::Forced(Tier::Subpass) => &[Tier::Subpass],
            Self::Forced(Tier::Copy) => &[Tier::Copy],
        }
    }
}

struct Frontend(VulkanInterface);
unsafe impl Send for Frontend {}

struct Active {
    frontend: Frontend,
    renderer: Renderer,
}

impl Active {
    fn retire(self) {
        unsafe { self.renderer.retire(&self.frontend.0) };
    }
}

#[derive(Default)]
pub(super) struct VideoState {
    choice: Option<Choice>,
    generation: u64,
    active: Option<Active>,
}

#[derive(Clone, Copy)]
pub(super) struct Token {
    epoch: u64,
    generation: u64,
}

impl VideoState {
    pub(super) fn token(&self, epoch: u64) -> Option<Token> {
        self.choice.map(|_| Token {
            epoch,
            generation: self.generation,
        })
    }

    pub(super) fn close(self) {
        negotiation::clear();
        if let Some(active) = self.active {
            active.retire();
        }
    }
}

fn pending(epoch: u64) -> bool {
    let rt = runtime();
    rt.epoch == epoch && rt.phase == Phase::Negotiating
}

fn current(token: Token) -> bool {
    let rt = runtime();
    rt.epoch == token.epoch
        && rt.hardware.generation == token.generation
        && rt.hardware.choice.is_some()
}

pub(super) fn register(env: EnvironmentFn) {
    let mut options = [
        Variable {
            key: OPTION.as_ptr(),
            value: c"Diagnostic Vulkan feedback (reload); auto|local|subpass|copy".as_ptr(),
        },
        Variable {
            key: ptr::null(),
            value: ptr::null(),
        },
    ];
    unsafe {
        env(SET_VARIABLES, options.as_mut_ptr().cast());
    }
}

fn choice(env: EnvironmentFn) -> Choice {
    let mut option = Variable {
        key: OPTION.as_ptr(),
        value: ptr::null(),
    };
    if unsafe { env(GET_VARIABLE, (&raw mut option).cast()) } && !option.value.is_null() {
        match unsafe { CStr::from_ptr(option.value) }.to_bytes() {
            b"local" => Choice::Forced(Tier::LocalRead),
            b"subpass" => Choice::Forced(Tier::Subpass),
            b"copy" => Choice::Forced(Tier::Copy),
            _ => Choice::Auto,
        }
    } else {
        Choice::Auto
    }
}

pub(super) fn request(env: EnvironmentFn, epoch: u64) -> Option<bool> {
    let mut preferred: c_int = 0;
    unsafe {
        env(GET_PREFERRED_HW_RENDER, (&raw mut preferred).cast());
    }
    if !pending(epoch) {
        return None;
    }
    if preferred != CONTEXT_VULKAN {
        return Some(false);
    }
    let choice = choice(env);
    {
        let mut rt = runtime();
        if rt.epoch != epoch || rt.phase != Phase::Negotiating {
            return None;
        }
        rt.hardware.choice = Some(choice);
    }
    let mut hw = HwRenderCallback {
        context_type: CONTEXT_VULKAN,
        context_reset: Some(context_reset),
        context_destroy: Some(context_destroy),
        ..Default::default()
    };
    let accepted = unsafe { env(SET_HW_RENDER, (&raw mut hw).cast()) };
    if !pending(epoch) {
        return None;
    }
    if accepted {
        negotiation::install(
            env,
            matches!(choice, Choice::Auto | Choice::Forced(Tier::LocalRead)),
        );
    } else {
        let old = core::mem::take(&mut runtime().hardware);
        old.close();
    }
    pending(epoch).then_some(accepted)
}

fn interface(env: EnvironmentFn, token: Token) -> Option<VulkanInterface> {
    let mut base: *const InterfaceHeader = ptr::null();
    if !unsafe { env(GET_HW_RENDER_INTERFACE, (&raw mut base).cast()) }
        || !current(token)
        || base.is_null()
        || !base.is_aligned()
    {
        return None;
    }
    let header = unsafe { base.read() };
    if header.interface_type != INTERFACE_VULKAN
        || header.interface_version != VULKAN_INTERFACE_VERSION
    {
        return None;
    }
    let full = base.cast::<VulkanInterface>();
    if !full.is_aligned() {
        return None;
    }
    let api = unsafe { full.read() };
    api.get_sync_index?;
    api.get_sync_index_mask?;
    api.wait_sync_index?;
    api.set_image?;
    api.set_command_buffers?;
    api.lock_queue?;
    api.unlock_queue?;
    Some(api)
}

fn message(env: EnvironmentFn, text: &CStr) {
    let mut msg = RetroMessage {
        msg: text.as_ptr(),
        frames: 120,
    };
    unsafe {
        env(ENVIRONMENT_SET_MESSAGE, (&raw mut msg).cast());
    }
}

unsafe extern "C" fn context_reset() {
    let (env, choice, token, lost) = {
        let mut rt = runtime();
        let (Some(env), Some(choice)) = (rt.callbacks.environment, rt.hardware.choice) else {
            return;
        };
        if !matches!(rt.phase, Phase::Negotiating | Phase::Loaded) {
            return;
        }
        rt.hardware.generation = rt.hardware.generation.wrapping_add(1);
        let token = Token {
            epoch: rt.epoch,
            generation: rt.hardware.generation,
        };
        (env, choice, token, rt.hardware.active.take())
    };
    drop(lost);
    if let Some(api) = interface(env, token) {
        for &tier in choice.candidates(negotiation::enabled_for(api.device)) {
            let renderer = match unsafe { Renderer::prepare(&api, tier) } {
                Ok(renderer) => renderer,
                Err(
                    vk::Result::ERROR_FEATURE_NOT_PRESENT
                    | vk::Result::ERROR_FORMAT_NOT_SUPPORTED
                    | vk::Result::ERROR_EXTENSION_NOT_PRESENT,
                ) => continue,
                Err(_) => break,
            };
            {
                let mut rt = runtime();
                if rt.epoch != token.epoch || rt.hardware.generation != token.generation {
                    return;
                }
                rt.hardware.active = Some(Active {
                    frontend: Frontend(api),
                    renderer,
                });
            }
            message(
                env,
                match tier {
                    Tier::LocalRead => c"Obelisk Vulkan: local",
                    Tier::Subpass => c"Obelisk Vulkan: subpass",
                    Tier::Copy => c"Obelisk Vulkan: copy",
                },
            );
            return;
        }
    }
    if current(token) {
        message(
            env,
            c"Obelisk Vulkan unavailable; reload with a software video driver.",
        );
    }
}

unsafe extern "C" fn context_destroy() {
    let old = {
        let mut rt = runtime();
        rt.hardware.generation = rt.hardware.generation.wrapping_add(1);
        rt.hardware.active.take()
    };
    if let Some(active) = old {
        active.retire();
    }
}

pub(super) fn frame(token: Token, video: unsafe extern "C" fn(*const c_void, u32, u32, usize)) {
    let api = {
        let rt = runtime();
        if rt.epoch != token.epoch || rt.hardware.generation != token.generation {
            return;
        }
        let Some(active) = &rt.hardware.active else {
            return;
        };
        active.frontend.0
    };
    let (Some(mask_fn), Some(index_fn), Some(wait), Some(image_fn), Some(commands)) = (
        api.get_sync_index_mask,
        api.get_sync_index,
        api.wait_sync_index,
        api.set_image,
        api.set_command_buffers,
    ) else {
        return;
    };
    let mask = unsafe { mask_fn(api.handle) };
    if !current(token) {
        return;
    }
    let index = unsafe { index_fn(api.handle) };
    let (cmd, image) = {
        let rt = runtime();
        if rt.epoch != token.epoch || rt.hardware.generation != token.generation {
            return;
        }
        let Some((cmd, image)) = rt
            .hardware
            .active
            .as_ref()
            .and_then(|active| active.renderer.frame(index, mask))
        else {
            return;
        };
        (cmd, *image)
    };
    unsafe {
        wait(api.handle);
    }
    if !current(token) {
        return;
    }
    unsafe {
        image_fn(api.handle, &image, 0, ptr::null(), vk::QUEUE_FAMILY_IGNORED);
    }
    if !current(token) {
        return;
    }
    unsafe {
        commands(api.handle, 1, &cmd);
    }
    if current(token) {
        unsafe {
            video(HW_FRAME_BUFFER_VALID, super::SIDE, super::SIDE, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn advertised_support_is_not_enablement() {
        assert_eq!(Choice::Auto.candidates(false), [Tier::Subpass, Tier::Copy]);
        assert!(Choice::Forced(Tier::LocalRead).candidates(false).is_empty());
        assert_eq!(
            Choice::Auto.candidates(true),
            [Tier::LocalRead, Tier::Subpass, Tier::Copy]
        );
        assert_eq!(Choice::Forced(Tier::Copy).candidates(true), [Tier::Copy]);
    }
}
