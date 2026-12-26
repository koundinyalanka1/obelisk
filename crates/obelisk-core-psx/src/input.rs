//! PS1 controllers as the frontend sees them: the device types offered per
//! port, the button and stick names, RetroPad input and rumble.
use super::{Callbacks, Ports};
use crate::ps1::{Controller, Rumble};
use core::ffi::{CStr, c_uint};
use core::ptr;
use obelisk_abi::raw::{
    DEVICE_ANALOG, DEVICE_ID_ANALOG_X, DEVICE_ID_ANALOG_Y, DEVICE_ID_JOYPAD_A, DEVICE_ID_JOYPAD_B,
    DEVICE_ID_JOYPAD_DOWN, DEVICE_ID_JOYPAD_L, DEVICE_ID_JOYPAD_L2, DEVICE_ID_JOYPAD_L3,
    DEVICE_ID_JOYPAD_LEFT, DEVICE_ID_JOYPAD_R, DEVICE_ID_JOYPAD_R2, DEVICE_ID_JOYPAD_R3,
    DEVICE_ID_JOYPAD_RIGHT, DEVICE_ID_JOYPAD_SELECT, DEVICE_ID_JOYPAD_START, DEVICE_ID_JOYPAD_UP,
    DEVICE_ID_JOYPAD_X, DEVICE_ID_JOYPAD_Y, DEVICE_INDEX_ANALOG_LEFT, DEVICE_INDEX_ANALOG_RIGHT,
    DEVICE_JOYPAD, DEVICE_TYPE_SHIFT, ENVIRONMENT_GET_RUMBLE_INTERFACE,
    ENVIRONMENT_SET_CONTROLLER_INFO, ENVIRONMENT_SET_INPUT_DESCRIPTORS, EnvironmentFn,
    GET_VARIABLE, RUMBLE_STRONG, RUMBLE_WEAK, RetroControllerDescription, RetroControllerInfo,
    RetroInputDescriptor, RetroRumbleInterface, SetRumbleState, Variable, device_subclass,
};

pub(super) const OPTION: &CStr = c"obelisk_ps1_analog";

/// The DualShock's device id: the one RetroPal and other PS1 cores use.
pub(super) const DUALSHOCK: c_uint = device_subclass(DEVICE_ANALOG, 1);

/// Each RetroPad button and the PS1 switch bit it presses, by position:
/// the bottom face button is Cross, the right one Circle.
const BUTTONS: [(u32, u16, &CStr); 16] = [
    (DEVICE_ID_JOYPAD_SELECT, 1 << 0, c"Select"),
    (DEVICE_ID_JOYPAD_L3, 1 << 1, c"L3"),
    (DEVICE_ID_JOYPAD_R3, 1 << 2, c"R3"),
    (DEVICE_ID_JOYPAD_START, 1 << 3, c"Start"),
    (DEVICE_ID_JOYPAD_UP, 1 << 4, c"D-Pad Up"),
    (DEVICE_ID_JOYPAD_RIGHT, 1 << 5, c"D-Pad Right"),
    (DEVICE_ID_JOYPAD_DOWN, 1 << 6, c"D-Pad Down"),
    (DEVICE_ID_JOYPAD_LEFT, 1 << 7, c"D-Pad Left"),
    (DEVICE_ID_JOYPAD_L2, 1 << 8, c"L2"),
    (DEVICE_ID_JOYPAD_R2, 1 << 9, c"R2"),
    (DEVICE_ID_JOYPAD_L, 1 << 10, c"L1"),
    (DEVICE_ID_JOYPAD_R, 1 << 11, c"R1"),
    (DEVICE_ID_JOYPAD_X, 1 << 12, c"Triangle"),
    (DEVICE_ID_JOYPAD_A, 1 << 13, c"Circle"),
    (DEVICE_ID_JOYPAD_B, 1 << 14, c"Cross"),
    (DEVICE_ID_JOYPAD_Y, 1 << 15, c"Square"),
];

/// The stick axes in the order the DualShock sends them.
const STICKS: [(u32, u32, &CStr); 4] = [
    (
        DEVICE_INDEX_ANALOG_RIGHT,
        DEVICE_ID_ANALOG_X,
        c"Right Stick X",
    ),
    (
        DEVICE_INDEX_ANALOG_RIGHT,
        DEVICE_ID_ANALOG_Y,
        c"Right Stick Y",
    ),
    (
        DEVICE_INDEX_ANALOG_LEFT,
        DEVICE_ID_ANALOG_X,
        c"Left Stick X",
    ),
    (
        DEVICE_INDEX_ANALOG_LEFT,
        DEVICE_ID_ANALOG_Y,
        c"Left Stick Y",
    ),
];

/// Static frontend data: raw pointers into other statics, never written.
struct Shared<T>(T);
unsafe impl<T> Sync for Shared<T> {}

static TYPES: Shared<[RetroControllerDescription; 2]> = Shared([
    RetroControllerDescription {
        desc: c"PlayStation Digital Controller".as_ptr(),
        id: DEVICE_JOYPAD,
    },
    RetroControllerDescription {
        desc: c"DualShock".as_ptr(),
        id: DUALSHOCK,
    },
]);

const PORT_INFO: RetroControllerInfo = RetroControllerInfo {
    types: TYPES.0.as_ptr(),
    num_types: TYPES.0.len() as c_uint,
};

static CONTROLLERS: Shared<[RetroControllerInfo; 3]> = Shared([
    PORT_INFO,
    PORT_INFO,
    RetroControllerInfo {
        types: ptr::null(),
        num_types: 0,
    },
]);

const PER_PORT: usize = BUTTONS.len() + STICKS.len();

static DESCRIPTORS: Shared<[RetroInputDescriptor; 2 * PER_PORT + 1]> = Shared({
    let mut all = [RetroInputDescriptor {
        port: 0,
        device: 0,
        index: 0,
        id: 0,
        description: ptr::null(),
    }; 2 * PER_PORT + 1];
    let mut port = 0;
    while port < 2 {
        let mut i = 0;
        while i < PER_PORT {
            let (device, index, id, description) = if i < BUTTONS.len() {
                let (id, _, name) = BUTTONS[i];
                (DEVICE_JOYPAD, 0, id, name)
            } else {
                let (index, id, name) = STICKS[i - BUTTONS.len()];
                (DEVICE_ANALOG, index, id, name)
            };
            all[port * PER_PORT + i] = RetroInputDescriptor {
                port: port as c_uint,
                device,
                index,
                id,
                description: description.as_ptr(),
            };
            i += 1;
        }
        port += 1;
    }
    all
});

/// Offers both controller types in each port and names their inputs.
pub(super) fn register(env: EnvironmentFn) {
    unsafe {
        env(
            ENVIRONMENT_SET_CONTROLLER_INFO,
            CONTROLLERS.0.as_ptr().cast_mut().cast(),
        );
        env(
            ENVIRONMENT_SET_INPUT_DESCRIPTORS,
            DESCRIPTORS.0.as_ptr().cast_mut().cast(),
        );
    }
}

/// Whether a DualShock starts in analog mode, from `obelisk_ps1_analog`.
pub(super) fn analog_option(env: EnvironmentFn) -> Result<bool, &'static str> {
    let mut var = Variable {
        key: OPTION.as_ptr(),
        value: ptr::null(),
    };
    if !unsafe { env(GET_VARIABLE, (&raw mut var).cast()) } || var.value.is_null() {
        return Ok(false);
    }
    match unsafe { CStr::from_ptr(var.value) }.to_bytes() {
        b"digital" => Ok(false),
        b"analog" => Ok(true),
        _ => Err("Invalid obelisk_ps1_analog value."),
    }
}

/// The frontend's rumble callback, if it offers one.
pub(super) fn rumble_interface(env: EnvironmentFn) -> Option<SetRumbleState> {
    let mut interface = RetroRumbleInterface::default();
    if unsafe {
        env(
            ENVIRONMENT_GET_RUMBLE_INTERFACE,
            (&raw mut interface).cast(),
        )
    } {
        interface.set_rumble_state
    } else {
        None
    }
}

/// What one port presents this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Input {
    pub(super) controller: Controller,
    pub(super) buttons: u16,
    pub(super) sticks: [u8; 4],
}

/// The controller a frontend device plugs in: a joypad or any subclass of
/// it is a digital pad, any analog subclass a DualShock, anything else
/// leaves the port empty.
pub(super) fn controller(device: c_uint, analog: bool) -> Option<Controller> {
    match device & ((1 << DEVICE_TYPE_SHIFT) - 1) {
        DEVICE_JOYPAD => Some(Controller::Digital),
        DEVICE_ANALOG => Some(Controller::DualShock { analog }),
        _ => None,
    }
}

/// A Libretro axis, −32768 left or up to 32767 right or down, as a stick
/// byte with 0 at 80h.
pub(super) fn stick_byte(value: i16) -> u8 {
    ((i32::from(value) + 0x8000) >> 8) as u8
}

/// The controllers to present this frame. Reads the frontend's input
/// without holding any lock.
pub(super) fn read(cb: Callbacks, ports: Ports, analog: bool, count: usize) -> [Option<Input>; 8] {
    let mut inputs = [None; 8];
    for (port, (slot, device)) in inputs.iter_mut().zip(ports.0).take(count).enumerate() {
        let Some(controller) = controller(device, analog) else {
            continue;
        };
        let port = port as c_uint;
        let mut input = Input {
            controller,
            buttons: 0,
            sticks: crate::ps1::STICKS_CENTERED,
        };
        if let Some(state) = cb.input {
            for (id, bit, _) in BUTTONS {
                if unsafe { state(port, DEVICE_JOYPAD, 0, id) } != 0 {
                    input.buttons |= bit;
                }
            }
            if controller != Controller::Digital {
                for (byte, (index, id, _)) in input.sticks.iter_mut().zip(STICKS) {
                    *byte = stick_byte(unsafe { state(port, DEVICE_ANALOG, index, id) });
                }
            }
        }
        *slot = Some(input);
    }
    inputs
}

/// The rumble calls that bring the frontend from `told` to `now`: the
/// large motor is the strong effect, the small one the weak.
pub(super) fn rumble_changes(told: Rumble, now: Rumble) -> [Option<(c_uint, u16)>; 2] {
    let strength = |r: Rumble| (u16::from(r.large) * 257, if r.small { u16::MAX } else { 0 });
    let (strong, weak) = strength(now);
    let (was_strong, was_weak) = strength(told);
    [
        (strong != was_strong).then_some((RUMBLE_STRONG, strong)),
        (weak != was_weak).then_some((RUMBLE_WEAK, weak)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use obelisk_abi::raw::DEVICE_NONE;

    #[test]
    fn multitap_input_is_explicit_and_never_polled_for_ps1() {
        let mut p = Ports::default();
        let empty = read(Callbacks::default(), p, false, 8);
        assert_eq!(empty.iter().flatten().count(), 2);
        p.0[3] = DEVICE_JOYPAD;
        p.0[7] = DUALSHOCK;
        let ps1 = read(Callbacks::default(), p, false, 2);
        assert_eq!(ps1, empty);
        let ps2 = read(Callbacks::default(), p, true, 8);
        assert_eq!(ps2.iter().flatten().count(), 4);
        assert_eq!(ps2[3].unwrap().controller, Controller::Digital);
        assert_eq!(
            ps2[7].unwrap().controller,
            Controller::DualShock { analog: true }
        );
    }

    #[test]
    fn devices_plug_controllers_by_base_type() {
        assert_eq!(DUALSHOCK, 517);
        assert_eq!(controller(DEVICE_JOYPAD, true), Some(Controller::Digital));
        let joypad_subclass = device_subclass(DEVICE_JOYPAD, 3);
        assert_eq!(
            controller(joypad_subclass, false),
            Some(Controller::Digital)
        );
        for analog in [false, true] {
            assert_eq!(
                controller(DUALSHOCK, analog),
                Some(Controller::DualShock { analog })
            );
            assert_eq!(
                controller(device_subclass(DEVICE_ANALOG, 0), analog),
                Some(Controller::DualShock { analog })
            );
        }
        assert_eq!(controller(DEVICE_NONE, false), None);
        assert_eq!(controller(2, false), None);
    }

    #[test]
    fn axes_map_to_stick_bytes_with_zero_at_80h() {
        let cases = [
            (i16::MIN, 0x00),
            (-0x7f00, 0x01),
            (-1, 0x7f),
            (0, 0x80),
            (0xff, 0x80),
            (0x100, 0x81),
            (0x1234, 0x92),
            (i16::MAX, 0xff),
        ];
        for (axis, byte) in cases {
            assert_eq!(stick_byte(axis), byte, "{axis}");
        }
    }

    #[test]
    fn only_changed_motors_are_reported() {
        let off = Rumble::default();
        let both = Rumble {
            small: true,
            large: 0x80,
        };
        assert_eq!(rumble_changes(off, off), [None, None]);
        assert_eq!(
            rumble_changes(off, both),
            [Some((RUMBLE_STRONG, 0x8080)), Some((RUMBLE_WEAK, 0xffff))]
        );
        let full = Rumble {
            small: true,
            large: 0xff,
        };
        assert_eq!(
            rumble_changes(both, full),
            [Some((RUMBLE_STRONG, 0xffff)), None]
        );
        assert_eq!(
            rumble_changes(full, off),
            [Some((RUMBLE_STRONG, 0)), Some((RUMBLE_WEAK, 0))]
        );
    }

    #[test]
    fn descriptors_name_sixteen_buttons_and_four_axes_per_port() {
        let all = &DESCRIPTORS.0;
        assert!(all[2 * PER_PORT].description.is_null());
        for (i, d) in all[..2 * PER_PORT].iter().enumerate() {
            assert_eq!(d.port as usize, i / PER_PORT);
            assert!(!d.description.is_null());
            let analog = i % PER_PORT >= BUTTONS.len();
            assert_eq!(d.device, if analog { DEVICE_ANALOG } else { DEVICE_JOYPAD });
        }
        let [port1, port2, end] = &CONTROLLERS.0;
        assert_eq!((port1.num_types, port2.num_types, end.num_types), (2, 2, 0));
        assert!(end.types.is_null());
    }
}
