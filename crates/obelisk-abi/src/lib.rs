#![no_std]

#[cfg(feature = "vulkan")]
pub mod vulkan;

pub mod retropal_metal;

pub mod raw {
    use core::ffi::{c_char, c_double, c_float, c_uint, c_void};

    pub const API_VERSION: u32 = 1;
    pub const ENVIRONMENT_SET_DISK_CONTROL_INTERFACE: u32 = 13;
    #[repr(C)]
    pub struct RetroDiskControlCallback {
        pub set_eject_state: extern "C" fn(bool) -> bool,
        pub get_eject_state: extern "C" fn() -> bool,
        pub get_image_index: extern "C" fn() -> c_uint,
        pub set_image_index: extern "C" fn(c_uint) -> bool,
        pub get_num_images: extern "C" fn() -> c_uint,
        pub replace_image_index: unsafe extern "C" fn(c_uint, *const RetroGameInfo) -> bool,
        pub add_image_index: extern "C" fn() -> bool,
    }

    pub const ENVIRONMENT_GET_LOG_INTERFACE: u32 = 27;
    pub const LOG_INFO: core::ffi::c_int = 1;
    pub type LogPrintf = unsafe extern "C" fn(core::ffi::c_int, *const c_char, ...);
    #[repr(C)]
    pub struct RetroLogCallback {
        pub log: Option<LogPrintf>,
    }

    pub const ENVIRONMENT_SET_MESSAGE: u32 = 6;
    pub const ENVIRONMENT_SET_MEMORY_MAPS: u32 = 36 | 0x10000;
    pub const ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS: u32 = 42 | 0x10000;
    pub const MEMORY_SAVE_RAM: u32 = 0;
    pub const MEMORY_SYSTEM_RAM: u32 = 2;
    pub const MEMDESC_SYSTEM_RAM: u64 = 1 << 2;
    pub const ENVIRONMENT_GET_VFS_INTERFACE: u32 = 45 | 0x10000;
    pub const VFS_FILE_ACCESS_READ: u32 = 1;
    pub const VFS_FILE_ACCESS_HINT_NONE: u32 = 0;
    pub const VFS_SEEK_POSITION_START: core::ffi::c_int = 0;
    pub const ENVIRONMENT_SET_PIXEL_FORMAT: u32 = 10;
    pub const ENVIRONMENT_SET_SYSTEM_AV_INFO: u32 = 32;
    pub const ENVIRONMENT_SET_GEOMETRY: u32 = 37;
    pub const ENVIRONMENT_SET_SUPPORT_NO_GAME: u32 = 18;
    pub const PIXEL_FORMAT_XRGB8888: u32 = 1;
    pub const ENVIRONMENT_GET_SYSTEM_DIRECTORY: u32 = 9;
    pub const GET_VARIABLE: u32 = 15;
    pub const SET_VARIABLES: u32 = 16;
    pub const REGION_PAL: u32 = 1;
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Variable {
        pub key: *const c_char,
        pub value: *const c_char,
    }
    pub const REGION_NTSC: u32 = 0;
    pub const DEVICE_NONE: u32 = 0;
    pub const DEVICE_JOYPAD: u32 = 1;
    /// A device subclass keeps its base type in the low 8 bits.
    pub const DEVICE_TYPE_SHIFT: u32 = 8;
    pub const DEVICE_ID_JOYPAD_B: u32 = 0;
    pub const DEVICE_ID_JOYPAD_Y: u32 = 1;
    pub const DEVICE_ID_JOYPAD_SELECT: u32 = 2;
    pub const DEVICE_ID_JOYPAD_START: u32 = 3;
    pub const DEVICE_ID_JOYPAD_UP: u32 = 4;
    pub const DEVICE_ID_JOYPAD_DOWN: u32 = 5;
    pub const DEVICE_ID_JOYPAD_LEFT: u32 = 6;
    pub const DEVICE_ID_JOYPAD_RIGHT: u32 = 7;
    pub const DEVICE_ID_JOYPAD_A: u32 = 8;
    pub const DEVICE_ID_JOYPAD_X: u32 = 9;
    pub const DEVICE_ID_JOYPAD_L: u32 = 10;
    pub const DEVICE_ID_JOYPAD_R: u32 = 11;
    pub const DEVICE_ID_JOYPAD_L2: u32 = 12;
    pub const DEVICE_ID_JOYPAD_R2: u32 = 13;
    pub const DEVICE_ID_JOYPAD_L3: u32 = 14;
    pub const DEVICE_ID_JOYPAD_R3: u32 = 15;
    pub const DEVICE_ANALOG: u32 = 5;
    pub const DEVICE_INDEX_ANALOG_LEFT: u32 = 0;
    pub const DEVICE_INDEX_ANALOG_RIGHT: u32 = 1;
    pub const DEVICE_ID_ANALOG_X: u32 = 0;
    pub const DEVICE_ID_ANALOG_Y: u32 = 1;
    pub const ENVIRONMENT_SET_INPUT_DESCRIPTORS: u32 = 11;
    pub const ENVIRONMENT_GET_RUMBLE_INTERFACE: u32 = 23;
    pub const ENVIRONMENT_SET_CONTROLLER_INFO: u32 = 35;
    pub const RUMBLE_STRONG: c_uint = 0;
    pub const RUMBLE_WEAK: c_uint = 1;

    /// `RETRO_DEVICE_SUBCLASS(base, id)`.
    pub const fn device_subclass(base: u32, id: u32) -> u32 {
        ((id + 1) << DEVICE_TYPE_SHIFT) | base
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RetroControllerDescription {
        pub desc: *const c_char,
        pub id: c_uint,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RetroControllerInfo {
        pub types: *const RetroControllerDescription,
        pub num_types: c_uint,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RetroInputDescriptor {
        pub port: c_uint,
        pub device: c_uint,
        pub index: c_uint,
        pub id: c_uint,
        pub description: *const c_char,
    }

    /// `retro_set_rumble_state_t`; the effect is a `retro_rumble_effect`.
    pub type SetRumbleState =
        unsafe extern "C" fn(port: c_uint, effect: c_uint, strength: u16) -> bool;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct RetroRumbleInterface {
        pub set_rumble_state: Option<SetRumbleState>,
    }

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
