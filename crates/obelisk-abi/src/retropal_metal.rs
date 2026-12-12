//! RetroPal extension V1. Both sides borrow the command buffer and BGRA8Unorm
//! texture for the synchronous encode call. The frontend commits, waits and
//! publishes the frame before returning. No callback survives the call.
use core::ffi::c_void;

pub const GET_METAL_V1: u32 = 0x4f42_0001;
pub type Encode = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool;
pub type Render = unsafe extern "C" fn(u32, u32, Encode, *mut c_void) -> bool;

#[repr(C)]
pub struct Interface {
    pub version: u32,
    pub render: Option<Render>,
}

/// V2 still encodes synchronously, but commits on the borrowed core draw
/// queue before returning true. The sink must keep the output surface alive
/// until completion. False means no commit. Neither callback nor context
/// survives the call. The core retains at most two committed command buffers
/// and waits for both before host mutation of VRAM or teardown.
pub const GET_METAL_V2: u32 = 0x4f42_0004;
pub type Submit = unsafe extern "C" fn(u32, u32, *mut c_void, Encode, *mut c_void) -> bool;

#[repr(C)]
pub struct InterfaceV2 {
    pub version: u32,
    pub submit: Option<Submit>,
}
