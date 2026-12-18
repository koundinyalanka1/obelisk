use crate::ps1::{Machine, Picture};
use obelisk_abi::raw::{EnvironmentFn, VideoRefresh};

#[cfg(test)]
use crate::ps1::MAX_PIXELS;
use std::sync::{Arc, Mutex, PoisonError};

pub(super) enum Output {
    #[cfg(not(target_os = "ios"))]
    Vulkan(Arc<Mutex<super::playstation_vulkan::Context>>),
    #[cfg(test)]
    Pixels(Box<[u32; MAX_PIXELS]>),
    #[cfg(target_os = "ios")]
    Metal(Arc<Mutex<gpu_hal::metal::Scanout>>),
}

// Kept alive by the session's single running-frame guard across frontend
// callbacks. This lets a frontend re-enter reset/unload without the guest lock.
pub(super) enum Frame {
    #[cfg(not(target_os = "ios"))]
    Vulkan(
        Arc<Mutex<super::playstation_vulkan::Context>>,
        Option<u64>,
        [u32; 4],
    ),
    #[cfg(test)]
    Pixels(*const u32),
    #[cfg(target_os = "ios")]
    Metal(Arc<Mutex<gpu_hal::metal::Scanout>>, Option<[u32; 4]>),
}

impl Output {
    #[cfg(test)]
    pub(super) fn pixels() -> Option<Self> {
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(MAX_PIXELS).ok()?;
        pixels.resize(MAX_PIXELS, 0);
        Some(Self::Pixels(pixels.into_boxed_slice().try_into().ok()?))
    }

    #[cfg(not(target_os = "ios"))]
    pub(super) fn negotiate(env: EnvironmentFn, profile: bool) -> Option<Self> {
        super::playstation_vulkan::request(env, profile).map(Self::Vulkan)
    }

    #[cfg(target_os = "ios")]
    pub(super) fn negotiate(env: EnvironmentFn, profile: bool) -> Option<Self> {
        use gpu_hal::metal::{Presenter, Scanout};
        use obelisk_abi::retropal_metal::{GET_METAL_V1, GET_METAL_V2, Interface, InterfaceV2};
        let mut v2 = InterfaceV2 {
            version: 2,
            submit: None,
        };
        let presenter = if unsafe { env(GET_METAL_V2, (&raw mut v2).cast()) } && v2.version == 2 {
            Presenter::Queued(v2.submit?)
        } else {
            let mut iface = Interface {
                version: 1,
                render: None,
            };
            if !unsafe { env(GET_METAL_V1, (&raw mut iface).cast()) } || iface.version != 1 {
                return None;
            }
            Presenter::Synchronous(iface.render?)
        };
        let scanout = unsafe { Scanout::new(presenter, profile) }?;
        Some(Self::Metal(Arc::new(Mutex::new(scanout))))
    }

    pub(super) fn take_stats(&mut self) -> gpu_hal::raster::DrawStats {
        match self {
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => vk
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_stats(),
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => metal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_stats(),
            #[cfg(test)]
            Self::Pixels(_) => Default::default(),
        }
    }

    pub(super) fn attach(&self, _machine: &mut Machine) {
        match self {
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => _machine.set_renderer(Box::new(Arc::clone(metal))),
            #[cfg(test)]
            Self::Pixels(_) => {}
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => _machine.set_renderer(Box::new(Arc::clone(vk))),
        }
    }

    pub(super) fn ready(&self) -> bool {
        match self {
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => vk.lock().unwrap_or_else(PoisonError::into_inner).ready(),
            #[cfg(target_os = "ios")]
            Self::Metal(_) => true,
            #[cfg(test)]
            Self::Pixels(_) => true,
        }
    }

    pub(super) fn prepare(&mut self, machine: &mut Machine) -> (Frame, Picture) {
        match self {
            #[cfg(test)]
            Self::Pixels(pixels) => {
                let picture = machine.scanout(pixels);
                (Frame::Pixels(pixels.as_ptr()), picture)
            }
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => {
                let (vram, display, uploads) = machine.scanout_staging();
                let generation = vk
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage(vram, uploads);
                (
                    Frame::Vulkan(Arc::clone(vk), generation, display),
                    machine.picture(),
                )
            }
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => {
                let (vram, display, uploads) = machine.scanout_staging();
                let staged = metal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage(vram, uploads);
                (
                    Frame::Metal(Arc::clone(metal), staged.then_some(display)),
                    machine.picture(),
                )
            }
        }
    }
}

impl Frame {
    pub(super) fn present(self, picture: Picture, _video: VideoRefresh) {
        match self {
            #[cfg(test)]
            Self::Pixels(data) => {
                if let Some(video) = _video {
                    unsafe {
                        video(
                            data.cast(),
                            picture.width as u32,
                            picture.height as u32,
                            picture.width * size_of::<u32>(),
                        )
                    }
                }
            }
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(_, None, _) => {}
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk, Some(generation), display) => super::playstation_vulkan::present(
                &vk,
                generation,
                [picture.width as u32, picture.height as u32],
                display,
                _video,
            ),
            #[cfg(target_os = "ios")]
            Self::Metal(_, None) => {}
            #[cfg(target_os = "ios")]
            Self::Metal(metal, Some(display)) => {
                metal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .present(picture.width as u32, picture.height as u32, display);
            }
        }
    }
}
