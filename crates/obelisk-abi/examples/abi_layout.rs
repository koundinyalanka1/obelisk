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
        "retro_disk_control_callback",
        obelisk_abi::raw::RetroDiskControlCallback,
        set_eject_state,
        get_eject_state,
        get_image_index,
        set_image_index,
        get_num_images,
        replace_image_index,
        add_image_index
    );
    layout!(
        "retro_memory_map",
        obelisk_abi::raw::RetroMemoryMap,
        descriptors,
        num_descriptors
    );
    layout!(
        "retro_controller_description",
        obelisk_abi::raw::RetroControllerDescription,
        desc,
        id
    );
    layout!(
        "retro_controller_info",
        obelisk_abi::raw::RetroControllerInfo,
        types,
        num_types
    );
    layout!(
        "retro_input_descriptor",
        obelisk_abi::raw::RetroInputDescriptor,
        port,
        device,
        index,
        id,
        description
    );
    layout!(
        "retro_rumble_interface",
        obelisk_abi::raw::RetroRumbleInterface,
        set_rumble_state
    );
    use obelisk_abi::raw as r;
    print!(
        "retro_device {} {} {}",
        r::DEVICE_NONE,
        r::DEVICE_JOYPAD,
        r::DEVICE_TYPE_SHIFT
    );
    for id in [
        r::DEVICE_ID_JOYPAD_B,
        r::DEVICE_ID_JOYPAD_Y,
        r::DEVICE_ID_JOYPAD_SELECT,
        r::DEVICE_ID_JOYPAD_START,
        r::DEVICE_ID_JOYPAD_UP,
        r::DEVICE_ID_JOYPAD_DOWN,
        r::DEVICE_ID_JOYPAD_LEFT,
        r::DEVICE_ID_JOYPAD_RIGHT,
        r::DEVICE_ID_JOYPAD_A,
        r::DEVICE_ID_JOYPAD_X,
        r::DEVICE_ID_JOYPAD_L,
        r::DEVICE_ID_JOYPAD_R,
        r::DEVICE_ID_JOYPAD_L2,
        r::DEVICE_ID_JOYPAD_R2,
        r::DEVICE_ID_JOYPAD_L3,
        r::DEVICE_ID_JOYPAD_R3,
    ] {
        print!(" {id}");
    }
    println!();
    println!(
        "retro_analog {} {} {} {} {} {} {}",
        r::DEVICE_ANALOG,
        r::DEVICE_INDEX_ANALOG_LEFT,
        r::DEVICE_INDEX_ANALOG_RIGHT,
        r::DEVICE_ID_ANALOG_X,
        r::DEVICE_ID_ANALOG_Y,
        r::RUMBLE_STRONG,
        r::RUMBLE_WEAK
    );
    println!(
        "retro_environment {} {} {}",
        r::ENVIRONMENT_SET_INPUT_DESCRIPTORS,
        r::ENVIRONMENT_GET_RUMBLE_INTERFACE,
        r::ENVIRONMENT_SET_CONTROLLER_INFO
    );
    println!(
        "retro_memory {} {}",
        r::MEMORY_SAVE_RAM,
        r::MEMORY_SYSTEM_RAM
    );
}
