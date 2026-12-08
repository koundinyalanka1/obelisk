//! Firmware images: a 512 KiB ROM read through the frontend and identified
//! by its SHA-1. Nothing here decides which image a session may use; the
//! core's frontend layer applies that policy (docs/firmware.md).

use obelisk_media::{MediaError, ReadAt};

pub const BIOS_SIZE: usize = 512 * 1024;
const READ_CHUNK: usize = 64 * 1024;

pub use obelisk_media::Region;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Sony(Region),
    OpenBios,
}

/// A qualified firmware image.
#[derive(Debug, Eq, PartialEq)]
pub struct Known {
    pub name: &'static str,
    pub kind: Kind,
    pub sha1: [u8; 20],
}

const fn digit(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("not a lowercase hex digit"),
    }
}

const fn hex(text: &str) -> [u8; 20] {
    let bytes = text.as_bytes();
    assert!(bytes.len() == 40);
    let mut out = [0; 20];
    let mut i = 0;
    while i < 40 {
        out[i / 2] = (digit(bytes[i]) << 4) | digit(bytes[i + 1]);
        i += 2;
    }
    out
}

/// Sony images from the libretro database's `System.dat`; OpenBIOS as
/// RetroPal bundles it. Release builds list nothing else.
const RELEASE: [Known; 5] = [
    Known {
        name: "SCPH-5501 v3.0A",
        kind: Kind::Sony(Region::NorthAmerica),
        sha1: hex("0555c6fae8906f3f09baf5988f00e55f88e9f30b"),
    },
    Known {
        name: "SCPH-1001 v2.2",
        kind: Kind::Sony(Region::NorthAmerica),
        sha1: hex("10155d8d6e6e832d6ea66db9bc098321fb5e8ebf"),
    },
    Known {
        name: "SCPH-5500 v3.0J",
        kind: Kind::Sony(Region::Japan),
        sha1: hex("b05def971d8ec59f346f2d9ac21fb742e3eb6917"),
    },
    Known {
        name: "SCPH-5502 v3.0E",
        kind: Kind::Sony(Region::Europe),
        sha1: hex("f6bc2d1f5eb6593de7d089c425ac681d6fffd3f0"),
    },
    Known {
        name: "OpenBIOS (RetroPal build)",
        kind: Kind::OpenBios,
        sha1: hex("bfd08f9d5c3def7b5b3662f9ec44af316f95aada"),
    },
];

pub fn identify(sha1: &[u8; 20]) -> Option<&'static Known> {
    #[cfg(feature = "firmware-probe")]
    const FIXTURES: [Known; 3] = [
        Known {
            name: "Synthetic disc reader",
            kind: Kind::OpenBios,
            sha1: hex("561d64626c30f586ad1a3b12ca5ab2cae9dce2ce"),
        },
        Known {
            name: "Synthetic PAL ROM",
            kind: Kind::Sony(Region::Europe),
            sha1: hex("8b7f70a1593a3f110038bca211c0b21503c5bc59"),
        },
        Known {
            name: "Synthetic OpenBIOS slot",
            kind: Kind::OpenBios,
            sha1: hex("ad4eef7d5c4e0986edd6cf27384f6dcfdfd561d4"),
        },
    ];
    #[cfg(feature = "firmware-probe")]
    if let Some(fixture) = FIXTURES.iter().find(|k| k.sha1 == *sha1) {
        return Some(fixture);
    }
    RELEASE.iter().find(|k| k.sha1 == *sha1)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirmwareError {
    Media(MediaError),
    /// Not exactly 512 KiB.
    Size,
    Allocation,
}

impl From<MediaError> for FirmwareError {
    fn from(error: MediaError) -> Self {
        Self::Media(error)
    }
}

/// A 512 KiB ROM image and its SHA-1, in one allocation made at load.
pub struct Firmware {
    pub(crate) rom: Box<[u8]>,
    sha1: [u8; 20],
}

impl Firmware {
    /// Reads the whole image in chunks of at most 64 KiB.
    pub fn read(source: &mut impl ReadAt) -> Result<Self, FirmwareError> {
        if source.byte_len() != BIOS_SIZE as u64 {
            return Err(FirmwareError::Size);
        }
        let mut rom = Vec::new();
        rom.try_reserve_exact(BIOS_SIZE)
            .map_err(|_| FirmwareError::Allocation)?;
        rom.resize(BIOS_SIZE, 0);
        for (i, chunk) in rom.chunks_mut(READ_CHUNK).enumerate() {
            source.read_exact_at((i * READ_CHUNK) as u64, chunk)?;
        }
        let sha1 = emu_common::sha1(&rom);
        Ok(Self {
            rom: rom.into_boxed_slice(),
            sha1,
        })
    }

    pub fn sha1(&self) -> [u8; 20] {
        self.sha1
    }

    pub fn known(&self) -> Option<&'static Known> {
        identify(&self.sha1)
    }
}
