use crate::{
    playstation::{disks::DiscRegion, probing},
    vfs::FrontendVfs,
};
use emu_common::PageRam;
use obelisk_abi::raw::EnvironmentFn;
use obelisk_media::{ReadAt, Region, Source};
use std::ffi::{CStr, CString};

const SIZE: usize = 4 << 20;
// The two optional module banks occupy separate expansion ROM windows.
// PS2SDK addrom2 uses their uncached aliases 0xbe000000 and 0xbe400000.
const BANK_SIZE: usize = 512 << 10;

pub(super) struct Rom {
    boot: PageRam<SIZE>,
    banks: [Option<Box<[u8]>>; 2],
}

impl Rom {
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            boot: PageRam::new()?,
            banks: [None, None],
        })
    }

    pub(super) fn attach(&mut self, vfs: &impl Source, path: &CStr, active: impl Fn() -> bool) {
        for (bank, extensions) in self
            .banks
            .iter_mut()
            .zip([[b"ROM1", b"rom1"], [b"ROM2", b"rom2"]])
        {
            *bank = associated(vfs, path, extensions, &active, |file| {
                let size = usize::try_from(file.byte_len()).ok()?;
                if !(16..=BANK_SIZE).contains(&size) || !size.is_multiple_of(16) {
                    return None;
                }
                let mut data = Vec::new();
                data.try_reserve_exact(size).ok()?;
                data.resize(size, 0);
                for (index, block) in data.chunks_mut(65536).enumerate() {
                    if !active() {
                        return None;
                    }
                    file.read_exact_at(index as u64 * 65536, block).ok()?;
                }
                Some(data.into_boxed_slice())
            });
        }
    }

    pub(super) fn read(&self, a: u32) -> Option<&[u8]> {
        let index = match a {
            0x1fc00000..=0x1fffffff => {
                return Some(&self.boot.as_slice()[a as usize & (SIZE - 1)..]);
            }
            0x1e000000..=0x1e07ffff => 0,
            0x1e400000..=0x1e47ffff => 1,
            _ => return None,
        };
        let bytes = self.banks[index].as_deref()?;
        let offset = a as usize & (BANK_SIZE - 1);
        (offset < bytes.len()).then(|| &bytes[offset..])
    }

    pub(super) fn identity(&self) -> [u8; 20] {
        let primary = emu_common::sha1(self.boot.as_slice());
        if self.banks.iter().all(Option::is_none) {
            return primary;
        }
        // Keep the original identifier without companions. Include each
        // installed bank in slot order, without embedding it in a state.
        let mut parts = [0; 62];
        parts[..20].copy_from_slice(&primary);
        for (slot, bank) in parts[20..]
            .as_chunks_mut::<21>()
            .0
            .iter_mut()
            .zip(&self.banks)
        {
            if let Some(data) = bank {
                slot[0] = 1;
                slot[1..].copy_from_slice(&emu_common::sha1(data));
            }
        }
        emu_common::sha1(&parts)
    }
}

pub(crate) struct Firmware {
    pub(super) rom: Rom,
    pub(super) region: Region,
    pub(super) settings: Settings,
    pub(crate) discs: DiscRegion,
}
// Keep only the drive settings the board exposes. A companion dump is
// optional and is never modified. Config sections have different locations
// on early and late ROMs.
#[derive(Clone, Copy)]
pub(super) struct Settings {
    pub config: [u8; 256],
    pub area: [u8; 8],
}
impl Settings {
    pub(super) fn new(region: Region, version: u16, nvm: Option<&[u8; 1024]>) -> Self {
        let mut area = match region {
            Region::Japan => *b"JJjpnJJ\0",
            Region::NorthAmerica => *b"AAengAA\0",
            Region::Europe => *b"EEengEE\0",
        };
        let mut config = [0u8; 256];
        if let Some(data) = nvm {
            let late = version >= 170;
            if late && data[0x180..0x187].iter().all(u8::is_ascii_alphabetic) {
                area.copy_from_slice(&data[0x180..0x188]);
            }
            let offsets = if late {
                [0x270, 0x2b0, 0x200]
            } else {
                [0x280, 0x300, 0x200]
            };
            for ((start, count), offset) in [(0, 4), (4, 2), (6, 7)].into_iter().zip(offsets) {
                config[start * 16..(start + count) * 16]
                    .copy_from_slice(&data[offset..offset + 16 * count]);
            }
        }
        Self { config, area }
    }
}

pub(super) fn companion(
    vfs: &impl Source,
    path: &CStr,
    active: impl Fn() -> bool,
) -> Option<[u8; 1024]> {
    associated(vfs, path, [b"NVM", b"nvm"], active, |file| {
        let mut data = [0; 1024];
        if file.byte_len() != 1024 {
            return None;
        }
        file.read_exact_at(0, &mut data).ok()?;
        Some(data)
    })
}

// Require the same stem as ROM0, including in directories with several
// BIOS versions. Never pair a generic file with an arbitrary console.
fn associated<S: Source, T, const N: usize>(
    vfs: &S,
    path: &CStr,
    extensions: [&[u8; N]; 2],
    active: impl Fn() -> bool,
    read: impl Fn(&mut S::File) -> Option<T>,
) -> Option<T> {
    let mut bytes = path.to_bytes().to_vec();
    let dot = bytes.iter().rposition(|b| *b == b'.')?;
    if bytes[dot..].iter().any(|c| matches!(c, b'/' | b'\\')) {
        return None;
    }
    let suffix = dot + 1;
    bytes.resize(suffix + N, 0);
    for ext in extensions {
        if !active() {
            return None;
        }
        bytes[suffix..].copy_from_slice(ext);
        let Ok(mut file) = vfs.open(&CString::new(bytes.as_slice()).ok()?) else {
            continue;
        };
        if let Some(data) = read(&mut file) {
            return Some(data);
        }
    }
    None
}

pub(crate) fn lookup(
    env: EnvironmentFn,
    vfs: FrontendVfs,
    epoch: u64,
    disc: Option<&obelisk_media::BootRecord>,
) -> Result<Firmware, String> {
    let region = disc.and_then(|record| record.region);
    const MISSING_DIR: &str = "PS2 disc identified. A frontend system directory with a compatible 4 MiB ROM0 is required.";
    let dir = crate::firmware::system_directory(env).map_err(|_| {
        if disc.is_some() {
            MISSING_DIR
        } else {
            "PS2 firmware requires a frontend system directory."
        }
    })?;
    let policy: fn(Region) -> DiscRegion = match crate::firmware::option(env, c"obelisk_ps2_bios")
        .as_deref()
        .map(CStr::to_bytes)
    {
        None | Some(b"auto") => DiscRegion::IfKnown,
        Some(b"strict_region") if disc.is_some() && region.is_none() => {
            return Err("PS2 strict region requires a recognized disc product code.".into());
        }
        Some(b"strict_region") => DiscRegion::Require,
        Some(b"any_region") => |_| DiscRegion::Any,
        _ => return Err("Invalid obelisk_ps2_bios value.".into()),
    };
    let mut fallback = None;
    for file in [
        // RetroPal validates and normalizes an imported dump to this name.
        "PS2_BIOS.bin",
        "scph39001.bin",
        "scph70012.bin",
        "scph39004.bin",
        "scph70004.bin",
        "scph30004r.bin",
        "SCPH-70004_BIOS_V12_PAL_200.BIN",
        "PS2 Bios 30004R V6 Pal.bin",
        "scph39000.bin",
        "scph70000.bin",
        "scph10000.bin",
        "ps2-bios.bin",
    ] {
        if !probing(epoch) {
            return Err("Load cancelled.".into());
        }
        let path = CString::new([dir.as_slice(), file.as_bytes()].concat()).unwrap();
        let Ok(mut f) = vfs.open(&path) else { continue };
        let Some((mut rom, found, version)) = read_rom(&mut f, || probing(epoch)) else {
            continue;
        };
        if region.is_some_and(|r| r != found)
            && (!matches!(policy(found), DiscRegion::Any) || fallback.is_some())
        {
            continue;
        }
        rom.attach(&vfs, &path, || probing(epoch));
        let image = Firmware {
            settings: Settings::new(
                found,
                version,
                companion(&vfs, &path, || probing(epoch)).as_ref(),
            ),
            rom,
            region: found,
            discs: policy(found),
        };
        if region.is_none_or(|r| r == found) {
            return Ok(image);
        }
        if matches!(image.discs, DiscRegion::Any) && fallback.is_none() {
            fallback = Some(image)
        }
    }
    fallback.ok_or_else(|| {
        "PS2 firmware unavailable. Check the 4 MiB ROM0, ROMVER and disc region.".into()
    })
}

pub(super) fn read_rom(
    file: &mut impl ReadAt,
    active: impl Fn() -> bool,
) -> Option<(Rom, Region, u16)> {
    if file.byte_len() != SIZE as u64 {
        return None;
    }
    let mut rom = Rom::new()?;
    for (i, dst) in rom.boot.as_mut_slice().chunks_mut(65536).enumerate() {
        if !active() {
            return None;
        }
        file.read_exact_at(i as u64 * 65536, dst).ok()?;
    }
    let (region, version) = identify(rom.boot.as_slice())?;
    Some((rom, region, version))
}

fn identify(rom: &[u8]) -> Option<(Region, u16)> {
    // RESET can branch to a stub or read CP0 PRId to distinguish EE and IOP.
    let reset = u32::from_le_bytes(*rom.first_chunk()?);
    if rom.len() != SIZE
        || !(matches!(reset, 0x04000000..=0x1fffffff) || reset & !(31 << 16) == 0x40007800)
    {
        return None;
    }
    for (i, entry) in rom.as_chunks::<16>().0.iter().take(32768).enumerate() {
        if &entry[..10] != b"RESET\0\0\0\0\0" {
            continue;
        }
        let size = |e: &[u8]| u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        if size(entry).checked_add(15)? & !15 != i * 16 {
            continue;
        }
        let mut pos = 0usize;
        for file in rom[i * 16..].as_chunks::<16>().0.iter().take(512) {
            if file[0] == 0 {
                break;
            }
            if &file[..10] == b"ROMVER\0\0\0\0" && matches!(size(file), 14 | 16) {
                let record = rom.get(pos..pos + size(file))?;
                let (v, padding) = record.split_at(14);
                if !padding.iter().all(|c| matches!(c, 0 | b'\n' | b'\r')) {
                    return None;
                }
                if !v[..4].iter().chain(&v[6..]).all(u8::is_ascii_digit)
                    || !v[5].is_ascii_uppercase()
                {
                    return None;
                }
                let version = v[..4]
                    .iter()
                    .fold(0u16, |n, &d| n * 10 + u16::from(d - b'0'));
                let region = match v[4] {
                    b'A' => Region::NorthAmerica,
                    b'E' | b'H' => Region::Europe,
                    b'J' | b'C' => Region::Japan,
                    _ => return None,
                };
                return Some((region, version));
            }
            pos = pos.checked_add(size(file))?.checked_add(15)? & !15;
            if pos > SIZE {
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Modules;
    struct Module(u8, u64);
    impl ReadAt for Module {
        fn byte_len(&self) -> u64 {
            self.1
        }
        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> obelisk_media::MediaResult<()> {
            assert!(offset + dst.len() as u64 <= self.1);
            dst.fill(self.0 + (offset / 65536) as u8);
            Ok(())
        }
    }
    impl Source for Modules {
        type File = Module;
        fn open(&self, path: &CStr) -> obelisk_media::MediaResult<Module> {
            Ok(match path.to_bytes() {
                b"system.v2/unit.ROM1" => Module(0x12, BANK_SIZE as u64),
                b"system.v2/unit.rom2" => Module(0x34, 32),
                b"system.v2/invalid.ROM1" => Module(0, 129),
                b"system.v2/invalid.ROM2" => Module(0, BANK_SIZE as u64 + 16),
                b"system.v2/rom1.bin" => panic!("unpaired dump"),
                _ => return Err(obelisk_media::MediaError::Io),
            })
        }
    }

    #[test]
    fn module_banks_need_matching_stems_and_affect_state_identity() {
        let mut rom = Rom::new().unwrap();
        let base = rom.identity();
        assert_eq!(base, emu_common::sha1(rom.boot.as_slice()));
        rom.attach(&Modules, c"system.v2/invalid.bin", || true);
        assert!(rom.banks.iter().all(Option::is_none));
        rom.attach(&Modules, c"system.v2/unit.bin", || false);
        assert!(rom.banks.iter().all(Option::is_none));
        rom.attach(&Modules, c"system.v2/unit.bin", || true);
        assert_eq!(rom.read(0x1e07ffff), Some(&[0x19][..]));
        assert!(rom.read(0x1e080000).is_none());
        assert_eq!(rom.read(0x1e40001f), Some(&[0x34][..]));
        assert!(rom.read(0x1e400020).is_none());
        let pair = rom.identity();
        assert_ne!(base, pair);
        rom.banks.swap(0, 1);
        assert_ne!(pair, rom.identity());
        rom.attach(&Modules, c"system.v2/unit", || true);
        assert!(rom.banks.iter().all(Option::is_none));
    }

    #[test]
    fn module_banks_are_shared_read_only_on_both_buses() {
        use crate::ps2::{Machine, iop_bus::IopBus};
        use cpu_r3000a::{Bus, Width};
        use cpu_r5900::EeBus;
        let mut machine = Machine::new(None, 0).unwrap();
        let mut rom = Rom::new().unwrap();
        rom.attach(&Modules, c"system.v2/unit.bin", || true);
        let b = &mut machine.board;
        b.rom = Some(rom);
        assert_eq!(b.load(0x1e000000, 4), Some(0x12121212));
        assert_eq!(b.load(0x1e400000, 2), Some(0x3434));
        let _ = b.store(0x1e400000, 2, 0);
        let mut bus = IopBus::<false>(&mut b.iop, b.rom.as_ref().unwrap());
        assert_eq!(bus.fetch32(0xbe010000).unwrap(), 0x13131313);
        assert_eq!(bus.read(0xbe400000, Width::Word).unwrap(), 0x34343434);
        let _ = bus.write(0xbe400000, Width::Byte, 0);
        assert_eq!(bus.read(0x9e400000, Width::Half).unwrap(), 0x3434);
        assert_eq!(bus.read(0xbe400020, Width::Word).unwrap(), 0);
    }

    #[test]
    fn romver_must_follow_the_directory_and_have_valid_padding() {
        let mut data = vec![0; SIZE];
        data[..4].copy_from_slice(&0x401a7800u32.to_le_bytes());
        for (i, (name, length)) in [("RESET", 256u32), ("ROMDIR", 64), ("ROMVER", 16)]
            .into_iter()
            .enumerate()
        {
            let start = 256 + i * 16;
            data[start..start + name.len()].copy_from_slice(name.as_bytes());
            data[start + 12..start + 16].copy_from_slice(&length.to_le_bytes());
        }
        data[320..336].copy_from_slice(b"0200EC20040614\n\0");
        assert_eq!(identify(&data), Some((Region::Europe, 200)));
        data[335] = b'!';
        assert_eq!(identify(&data), None);
        data[300] = 14;
        data[..4].copy_from_slice(&0x10000001u32.to_le_bytes());
        assert_eq!(identify(&data), Some((Region::Europe, 200)));
        data[321] = b'X';
        assert_eq!(identify(&data), None);
        data[321] = b'2';
        data[284..288].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(identify(&data), None);
    }

    #[test]
    fn settings_import_uses_versioned_sections() {
        let mut nvm = [0; 1024];
        nvm[0x180..0x188].copy_from_slice(b"EEgerEE\0");
        for (n, offset) in [0x280, 0x300, 0x200, 0x270, 0x2b0].into_iter().enumerate() {
            nvm[offset] = n as u8 + 1;
        }
        let load = |version| Settings::new(Region::Europe, version, Some(&nvm));
        let early = load(160);
        let late = load(200);
        assert_eq!([0, 64, 96].map(|n| early.config[n]), [1, 2, 3]);
        assert_eq!([0, 64, 96].map(|n| late.config[n]), [4, 5, 3]);
        assert_eq!(early.area, *b"EEengEE\0");
        assert_eq!(late.area, *b"EEgerEE\0");
    }
}
