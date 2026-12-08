//! RetroPal extension. Both sides borrow the command buffer and BGRA8Unorm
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
