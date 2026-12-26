//! Console field-boundary states. The fixed envelope keeps the Libretro rewind
//! buffer size stable across controller, tray and audio queue changes.
use super::{Guest, Ports, Running, Session};
use emu_common::state::{State, Stream};
use std::sync::atomic::Ordering;

pub(crate) const SIZE: usize = 4 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"OBLKPS1\0";
const VERSION: u32 = 1;
const HEADER: usize = 72;
const CRC: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);

fn identity(guest: &Guest, analog: bool, ports: Ports) -> [u8; 52] {
    let mut result = [0; 52];
    result[..20].copy_from_slice(&guest.machine.identity());
    if let Some(disks) = &guest.disks {
        result[20..40].copy_from_slice(&disks.state_identity());
        result[40] = 1;
    }
    result[41] = u8::from(analog);
    if matches!(&guest.machine, super::GuestMachine::Ps2(_)) {
        // The reserved halfword fits six two-bit controller models. A
        // two-pad session keeps the old identity, even across reloads.
        let mut taps = 0u16;
        for (n, &device) in ports.0[2..].iter().enumerate() {
            let kind = match crate::input::controller(device, analog) {
                None => 0,
                Some(crate::ps1::Controller::Digital) => 1,
                Some(crate::ps1::Controller::DualShock { .. }) => 2,
            };
            taps |= kind << (2 * n);
        }
        result[42..44].copy_from_slice(&taps.to_le_bytes());
    }
    for (dst, port) in result[44..].as_chunks_mut::<4>().0.iter_mut().zip(ports.0) {
        *dst = port.to_le_bytes();
    }
    result
}

fn encode(guest: &mut Guest, dest: &mut [u8]) -> Option<usize> {
    let capacity = dest.len();
    let mut stream = Stream::Write(dest);
    guest.machine.state(&mut stream).ok()?;
    Some(capacity - stream.remaining())
}

fn decode(guest: &mut Guest, src: &[u8]) -> bool {
    let mut stream = Stream::Read(src);
    guest.machine.state(&mut stream).is_ok() && stream.remaining() == 0
}

impl Session {
    pub(crate) fn state_size(&self) -> usize {
        if self.ps2 { 48 << 20 } else { SIZE }
    }
    fn magic(&self) -> &'static [u8; 8] {
        if self.ps2 { b"OBLKPS2\0" } else { MAGIC }
    }
    fn state_guard(&self) -> Option<Running<'_>> {
        self.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Running(&self.running))
    }

    pub(crate) fn write_state(&self, dest: &mut [u8], ports: Ports) -> bool {
        let Some(_guard) = self.state_guard() else {
            return false;
        };
        let mut guest = self.guest();
        let (header, data) = dest.split_at_mut(HEADER);
        let Some(len) = encode(&mut guest, data) else {
            return false;
        };
        header[..8].copy_from_slice(self.magic());
        header[8..12].copy_from_slice(&VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&(len as u32).to_le_bytes());
        header[16..20].copy_from_slice(&CRC.checksum(&data[..len]).to_le_bytes());
        header[20..].copy_from_slice(&identity(&guest, self.analog, ports));
        data[len..].fill(0);
        true
    }

    pub(crate) fn read_state(&self, src: &[u8], ports: Ports) -> bool {
        let (header, data) = src.split_at(HEADER);
        if &header[..8] != self.magic() || header[8..12] != VERSION.to_le_bytes() {
            return false;
        }
        let len = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
        let Some(data) = data.get(..len) else {
            return false;
        };
        if header[16..20] != CRC.checksum(data).to_le_bytes() {
            return false;
        }
        let Some(_guard) = self.state_guard() else {
            return false;
        };
        let mut guest = self.guest();
        if header[20..] != identity(&guest, self.analog, ports) {
            return false;
        }
        // RAM, scratchpad and card addresses are part of the frontend contract.
        // Keep their allocations on both success and a partial decode failure.
        let mut previous = Vec::new();
        if previous
            .try_reserve_exact(self.state_size() - HEADER)
            .is_err()
        {
            return false;
        }
        previous.resize(self.state_size() - HEADER, 0);
        let Some(used) = encode(&mut guest, &mut previous) else {
            return false;
        };
        if !decode(&mut guest, data) {
            let restored = decode(&mut guest, &previous[..used]);
            debug_assert!(restored, "a state written by this session must restore");
            return false;
        }
        self.cancel_frame();
        guest.restart_trace();
        true
    }
}
