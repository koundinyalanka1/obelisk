#![no_std]

#[cfg(feature = "vulkan")]
pub mod vulkan;

pub mod raw {
    use core::ffi::{c_char, c_double, c_float, c_uint, c_void};

    pub const API_VERSION: u32 = 1;
    pub const ENVIRONMENT_SET_MESSAGE: u32 = 6;
    pub const ENVIRONMENT_SET_MEMORY_MAPS: u32 = 36 | 0x10000;
    pub const ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS: u32 = 42 | 0x10000;
    pub const MEMORY_SYSTEM_RAM: u32 = 2;
    pub const MEMDESC_SYSTEM_RAM: u64 = 1 << 2;
    pub const ENVIRONMENT_GET_VFS_INTERFACE: u32 = 45 | 0x10000;
    pub const VFS_FILE_ACCESS_READ: u32 = 1;
    pub const VFS_FILE_ACCESS_HINT_NONE: u32 = 0;
    pub const VFS_SEEK_POSITION_START: core::ffi::c_int = 0;
    pub const ENVIRONMENT_SET_PIXEL_FORMAT: u32 = 10;
    pub const ENVIRONMENT_SET_SUPPORT_NO_GAME: u32 = 18;
    pub const PIXEL_FORMAT_XRGB8888: u32 = 1;
    pub const REGION_NTSC: u32 = 0;

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RetroGameInfo {
        pub path: *const c_char,
        pub data: *const c_void,
        pub size: usize,
        pub meta: *const c_char,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RetroSystemInfo {
        pub library_name: *const c_char,
        pub library_version: *const c_char,
        pub valid_extensions: *const c_char,
        pub need_fullpath: bool,
        pub block_extract: bool,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RetroGameGeometry {
        pub base_width: c_uint,
        pub base_height: c_uint,
        pub max_width: c_uint,
        pub max_height: c_uint,
        pub aspect_ratio: c_float,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RetroSystemTiming {
        pub fps: c_double,
        pub sample_rate: c_double,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct RetroSystemAvInfo {
        pub geometry: RetroGameGeometry,
        pub timing: RetroSystemTiming,
    }

    #[repr(C)]
    pub struct RetroMemoryDescriptor {
        pub flags: u64,
        pub ptr: *mut c_void,
        pub offset: usize,
        pub start: usize,
        pub select: usize,
        pub disconnect: usize,
        pub len: usize,
        pub addrspace: *const c_char,
    }

    #[repr(C)]
    pub struct RetroMemoryMap {
        pub descriptors: *const RetroMemoryDescriptor,
        pub num_descriptors: c_uint,
    }

    #[repr(C)]
    pub struct RetroMessage {
        pub msg: *const c_char,
        pub frames: c_uint,
    }

    #[repr(C)]
    pub struct RetroVfsFileHandle {
        _opaque: [u8; 0],
    }

    pub type VfsOpen =
        unsafe extern "C" fn(*const c_char, c_uint, c_uint) -> *mut RetroVfsFileHandle;
    pub type VfsClose = unsafe extern "C" fn(*mut RetroVfsFileHandle) -> core::ffi::c_int;
    pub type VfsPosition = unsafe extern "C" fn(*mut RetroVfsFileHandle) -> i64;
    pub type VfsSeek = unsafe extern "C" fn(*mut RetroVfsFileHandle, i64, core::ffi::c_int) -> i64;
    pub type VfsRead = unsafe extern "C" fn(*mut RetroVfsFileHandle, *mut c_void, u64) -> i64;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct RetroVfsInterfaceV1 {
        pub get_path: Option<unsafe extern "C" fn(*mut RetroVfsFileHandle) -> *const c_char>,
        pub open: Option<VfsOpen>,
        pub close: Option<VfsClose>,
        pub size: Option<VfsPosition>,
        pub tell: Option<VfsPosition>,
        pub seek: Option<VfsSeek>,
        pub read: Option<VfsRead>,
        pub write: Option<unsafe extern "C" fn(*mut RetroVfsFileHandle, *const c_void, u64) -> i64>,
        pub flush: Option<unsafe extern "C" fn(*mut RetroVfsFileHandle) -> core::ffi::c_int>,
        pub remove: Option<unsafe extern "C" fn(*const c_char) -> core::ffi::c_int>,
        pub rename: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> core::ffi::c_int>,
    }

    #[repr(C)]
    pub struct RetroVfsInterfaceInfo {
        pub required_interface_version: u32,
        pub iface: *mut RetroVfsInterfaceV1,
    }

    pub type EnvironmentFn = unsafe extern "C" fn(cmd: c_uint, data: *mut c_void) -> bool;
    pub type Environment = Option<EnvironmentFn>;
    pub type VideoRefresh = Option<
        unsafe extern "C" fn(data: *const c_void, width: c_uint, height: c_uint, pitch: usize),
    >;
    pub type AudioSample = Option<unsafe extern "C" fn(left: i16, right: i16)>;
    pub type AudioSampleBatch =
        Option<unsafe extern "C" fn(data: *const i16, frames: usize) -> usize>;
    pub type InputPoll = Option<unsafe extern "C" fn()>;
    pub type InputState = Option<
        unsafe extern "C" fn(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16,
    >;
}
