use crate::ps1::{Machine, Picture};
use obelisk_abi::raw::{EnvironmentFn, VideoRefresh};

#[cfg(test)]
use crate::ps1::MAX_PIXELS;
use std::sync::{Arc, Mutex, PoisonError};

pub(super) const FILTER_OPTION: &std::ffi::CStr = c"obelisk_ps1_filter";

/// Presentation only. Keep source dimensions, guest pixels and save data
/// independent of the frontend's selected filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Filter {
    Native,
    Pixel,
    Smooth,
    Sharp,
    Enhanced,
}

impl Filter {
    pub(super) fn read(env: EnvironmentFn) -> Result<Self, &'static str> {
        use obelisk_abi::raw::{GET_VARIABLE, Variable};
        let mut var = Variable {
            key: FILTER_OPTION.as_ptr(),
            value: core::ptr::null(),
        };
        if !unsafe { env(GET_VARIABLE, (&raw mut var).cast()) } || var.value.is_null() {
            return Ok(Self::Native);
        }
        match unsafe { std::ffi::CStr::from_ptr(var.value) }.to_bytes() {
            b"native" => Ok(Self::Native),
            b"pixel" => Ok(Self::Pixel),
            b"smooth" => Ok(Self::Smooth),
            b"sharp" => Ok(Self::Sharp),
            b"enhanced" => Ok(Self::Enhanced),
            _ => Err("Invalid obelisk_ps1_filter value."),
        }
    }

    fn doubles(self) -> bool {
        matches!(self, Self::Pixel | Self::Sharp | Self::Enhanced)
    }

    pub(super) fn max_width(self) -> u32 {
        if self.doubles() {
            1024
        } else {
            crate::ps1::MAX_WIDTH as u32
        }
    }

    /// The scanout shaders use the same four words on all three paths.
    /// W holds enabled, interlaced, odd, smooth, 2x, edge reconstruction,
    /// then source width and height. Leave the common native path at 0/1.
    fn configure(self, mut source: Picture, display: &mut [u32; 4]) -> Picture {
        // Packed RGB24 (typically video) stays byte-exact.
        if display[2] != 0 {
            return source;
        }
        let double = self.doubles() && source.width <= 512 && source.height <= 312;
        let smooth = matches!(self, Self::Smooth | Self::Enhanced);
        let edges = double && matches!(self, Self::Sharp | Self::Enhanced);
        if display[3] != 0 && (display[3] != 1 || double || smooth) {
            display[3] |= (u32::from(smooth) << 3)
                | (u32::from(double) << 4)
                | (u32::from(edges) << 5)
                | ((source.width as u32) << 8)
                | ((source.height as u32) << 20);
        }
        if double {
            source.width *= 2;
            source.height *= 2;
        }
        source
    }
}

pub(super) enum Output {
    Software(Box<[u32]>),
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
    pub(super) fn negotiate(env: EnvironmentFn, profile: bool, gs: bool) -> Option<Self> {
        super::playstation_vulkan::request(env, profile, gs).map(Self::Vulkan)
    }

    #[cfg(target_os = "ios")]
    pub(super) fn negotiate(env: EnvironmentFn, profile: bool, gs: bool) -> Option<Self> {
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
        let scanout = unsafe { Scanout::for_console(presenter, profile, gs) }?;
        Some(Self::Metal(Arc::new(Mutex::new(scanout))))
    }

    pub(super) fn ps2(env: EnvironmentFn) -> Option<Self> {
        let mut fmt = obelisk_abi::raw::PIXEL_FORMAT_XRGB8888;
        if !unsafe {
            env(
                obelisk_abi::raw::ENVIRONMENT_SET_PIXEL_FORMAT,
                (&raw mut fmt).cast(),
            )
        } {
            return None;
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(1280 * 1024).ok()?;
        pixels.resize(1280 * 1024, 0);
        Some(Self::Software(pixels.into_boxed_slice()))
    }
    pub(super) fn prepare_ps2(
        &mut self,
        m: &mut crate::ps2::Machine,
        filter: Filter,
    ) -> (Frame, Picture) {
        let mut picture = m.picture();
        let (w, h) = (picture.width, picture.height);
        let bob = m.bob;
        let gs = m.gs();
        let double = filter.doubles() && gs.display[2] & 1 == 0 && w <= 640 && h <= 512;
        let smooth = matches!(filter, Filter::Smooth | Filter::Enhanced);
        let edges = double && matches!(filter, Filter::Sharp | Filter::Enhanced);
        let flags = (w as u32) << 8
            | (h as u32) << 20
            | u32::from(double) << 4
            | u32::from(smooth) << 3
            | u32::from(edges) << 5;
        let field = if gs.display[2] & 3 == 3 {
            // Interlaced frame mode reads only one row per pair of lines.
            4
        } else if bob && gs.display[2] & 1 != 0 {
            1 | (gs.csr >> 12) as u32 & 2
        } else {
            0
        };
        let display = [0, gs.display[0] as u32, field, flags];
        if double {
            picture.width *= 2;
            picture.height *= 2
        }
        let out = match self {
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => {
                gs.finish();
                let generation = vk
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_gs(gs);
                return (Frame::Vulkan(Arc::clone(vk), generation, display), picture);
            }
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => {
                gs.finish();
                let ok = metal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_gs(gs);
                return (
                    Frame::Metal(Arc::clone(metal), ok.then_some(display)),
                    picture,
                );
            }
            Self::Software(out) => out,
            #[cfg(test)]
            Self::Pixels(_) => unreachable!(),
        };
        m.scanout(out);
        if double {
            for y in (0..h).rev() {
                for x in (0..w).rev() {
                    let v = out[y * w + x];
                    let i = y * 4 * w + x * 2;
                    out[i..i + 2].fill(v);
                    out[i + 2 * w..i + 2 * w + 2].fill(v)
                }
            }
        }
        (Frame::Pixels(out.as_ptr()), picture)
    }

    pub(super) fn take_stats(&mut self) -> gpu_hal::raster::DrawStats {
        match self {
            Self::Software(_) => Default::default(),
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
            Self::Software(_) => (),
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => _machine.set_renderer(Box::new(Arc::clone(metal))),
            #[cfg(test)]
            Self::Pixels(_) => {}
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => _machine.set_renderer(Box::new(Arc::clone(vk))),
        }
    }

    pub(super) fn attach_ps2(&self, machine: &mut crate::ps2::Machine) {
        match self {
            Self::Software(_) => (),
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => machine.gs().attach_backend(Box::new(Arc::clone(metal))),
            #[cfg(test)]
            Self::Pixels(_) => {}
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => machine.gs().attach_backend(Box::new(Arc::clone(vk))),
        }
    }

    pub(super) fn ready(&self) -> bool {
        match self {
            Self::Software(_) => true,
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => vk.lock().unwrap_or_else(PoisonError::into_inner).ready(),
            #[cfg(target_os = "ios")]
            Self::Metal(_) => true,
            #[cfg(test)]
            Self::Pixels(_) => true,
        }
    }

    pub(super) fn prepare(&mut self, machine: &mut Machine, filter: Filter) -> (Frame, Picture) {
        let picture = machine.picture();
        match self {
            Self::Software(_) => unreachable!(),
            #[cfg(test)]
            Self::Pixels(pixels) => {
                let picture = machine.scanout(pixels);
                (Frame::Pixels(pixels.as_ptr()), picture)
            }
            #[cfg(not(target_os = "ios"))]
            Self::Vulkan(vk) => {
                let (vram, mut display, uploads) = machine.scanout_staging();
                let picture = filter.configure(picture, &mut display);
                let generation = vk
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage(vram, uploads);
                (Frame::Vulkan(Arc::clone(vk), generation, display), picture)
            }
            #[cfg(target_os = "ios")]
            Self::Metal(metal) => {
                let (vram, mut display, uploads) = machine.scanout_staging();
                let picture = filter.configure(picture, &mut display);
                let staged = metal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage(vram, uploads);
                (
                    Frame::Metal(Arc::clone(metal), staged.then_some(display)),
                    picture,
                )
            }
        }
    }
}

impl Frame {
    pub(super) fn present(self, picture: Picture, _video: VideoRefresh) {
        match self {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: usize, height: usize) -> Picture {
        Picture {
            width,
            height,
            field_rate: 59.8261,
        }
    }

    #[test]
    fn filter_flags_describe_the_source_and_bound_the_output() {
        for (filter, scale, flags) in [
            (Filter::Native, 1, 1),
            (Filter::Pixel, 2, 1 | 16),
            (Filter::Smooth, 1, 1 | 8),
            (Filter::Sharp, 2, 1 | 16 | 32),
            (Filter::Enhanced, 2, 1 | 8 | 16 | 32),
        ] {
            let mut display = [101, 511, 0, 1];
            let src = picture(512, 312);
            let output = filter.configure(src, &mut display);
            assert_eq!(output.field_rate, src.field_rate);
            assert_eq!((output.width, output.height), (512 * scale, 312 * scale));
            assert!(output.width <= filter.max_width() as usize);
            assert!(output.height <= crate::ps1::MAX_HEIGHT);
            let size = if flags == 1 {
                0
            } else {
                (512 << 8) | (312 << 20)
            };
            assert_eq!(display, [101, 511, 0, flags | size]);
        }
    }

    #[test]
    fn enhanced_preserves_parity_blanking_and_packed_video() {
        for (width, height) in [(513, 240), (320, 313), (640, 480)] {
            for field in [3, 7] {
                let mut display = [0, 1, 0, field];
                let output = Filter::Enhanced.configure(picture(width, height), &mut display);
                assert_eq!((output.width, output.height), (width, height));
                assert_eq!(display[3] & 255, field | 8);
            }
        }
        let mut blank = [0; 4];
        let output = Filter::Enhanced.configure(picture(320, 240), &mut blank);
        assert_eq!((output.width, output.height), (640, 480));
        assert_eq!(blank[3], 0);

        let mut packed = [1, 2, 1, 1];
        let output = Filter::Enhanced.configure(picture(320, 240), &mut packed);
        assert_eq!((output.width, output.height), (320, 240));
        assert_eq!(packed, [1, 2, 1, 1]);
    }
}
