use core::mem::{align_of, offset_of, size_of};
use obelisk_abi::raw::{
    RetroGameGeometry, RetroGameInfo, RetroMessage, RetroSystemAvInfo, RetroSystemInfo,
    RetroSystemTiming, RetroVfsInterfaceInfo, RetroVfsInterfaceV1,
};

macro_rules! layout {
    ($name:literal, $ty:ty, $($field:ident),+ $(,)?) => {{
        print!("{} {} {}", $name, size_of::<$ty>(), align_of::<$ty>());
        $(print!(" {}", offset_of!($ty, $field));)+
        println!();
    }};
}

fn main() {
    layout!("retro_game_info", RetroGameInfo, path, data, size, meta);
    layout!(
        "retro_system_info",
        RetroSystemInfo,
        library_name,
        library_version,
        valid_extensions,
        need_fullpath,
        block_extract,
    );
    layout!(
        "retro_game_geometry",
        RetroGameGeometry,
        base_width,
        base_height,
        max_width,
        max_height,
        aspect_ratio,
    );
    layout!("retro_system_timing", RetroSystemTiming, fps, sample_rate);
    layout!("retro_system_av_info", RetroSystemAvInfo, geometry, timing);
    layout!(
        "retro_vfs_interface_info",
        RetroVfsInterfaceInfo,
        required_interface_version,
        iface
    );
    layout!(
        "retro_vfs_interface_v1",
        RetroVfsInterfaceV1,
        get_path,
        open,
        close,
        size,
        tell,
        seek,
        read,
        write,
        flush,
        remove,
        rename
    );
    layout!("retro_message", RetroMessage, msg, frames);
    layout!(
        "retro_memory_descriptor",
        obelisk_abi::raw::RetroMemoryDescriptor,
        flags,
        ptr,
        offset,
        start,
        select,
        disconnect,
        len,
        addrspace
    );
    layout!(
        "retro_memory_map",
        obelisk_abi::raw::RetroMemoryMap,
        descriptors,
        num_descriptors
    );
}
