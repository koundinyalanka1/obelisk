//! The data track's sector bytes and physical INDEX 01 positions.
use super::{MediaError, MediaResult, Mode, RAW_SIZE, SECTOR_SIZE, SYNC};

pub type CdSector = [u8; RAW_SIZE];

/// A cooked sector contains only its 2048 user bytes, starting at byte zero.
/// A raw sector retains all 2352 bytes, including headers and XA Form 2 data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectorFormat {
    Cooked,
    Mode1,
    Mode2,
    /// 588 interleaved signed stereo samples, little-endian.
    Audio,
}

/// Audio timeline boundaries before normalization to the first INDEX 01.
/// Synthetic gaps contain silence. Stored pregap samples come from the source.
pub(super) struct AudioExtent {
    pub start: u64,
    pub stored_start: u64,
    pub stored_end: u64,
    pub end: u64,
    pub file: usize,
    pub first_frame: u64,
}

pub(super) enum AudioFrame {
    Silence,
    Stored {
        file: usize,
        frame: u64,
        remaining: u64,
    },
}

impl Mode {
    pub(super) fn cd_format(self, raw: &[u8]) -> MediaResult<SectorFormat> {
        if raw.len() < self.stride() as usize {
            return Err(MediaError::Truncated);
        }
        match self {
            Self::Cooked => Ok(SectorFormat::Cooked),
            Self::Mode1 if raw.starts_with(&SYNC) && raw[15] == 1 => Ok(SectorFormat::Mode1),
            Self::XaForm1
                if raw.starts_with(&SYNC) && raw[15] == 2 && raw[16..20] == raw[20..24] =>
            {
                Ok(SectorFormat::Mode2)
            }
            _ => Err(MediaError::Invalid),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiscToc {
    /// INDEX 01 of each track in sectors relative to track 1, INDEX 01.
    starts: Vec<u32>,
    pregaps: Vec<u32>,
    data_track: usize,
    leadout: u32,
    origin: u64,
}

impl DiscToc {
    pub(super) fn single(count: u32) -> Self {
        Self {
            starts: vec![0],
            pregaps: vec![0],
            data_track: 0,
            leadout: count,
            origin: 0,
        }
    }

    /// Converts monotonically increasing INDEX 01 positions and the end of
    /// the final track into physical disc LBAs. The first track starts at zero.
    pub fn from_timeline(starts: &[u64], data_track: usize, end: u64) -> MediaResult<Self> {
        let origin = *starts.first().ok_or(MediaError::Invalid)?;
        if starts.len() > 99
            || data_track >= starts.len()
            || starts.windows(2).any(|p| p[0] >= p[1])
            || *starts.last().unwrap() >= end
        {
            return Err(MediaError::Invalid);
        }
        let relative = |n: u64| u32::try_from(n - origin).map_err(|_| MediaError::Limit);
        let starts = starts
            .iter()
            .copied()
            .map(relative)
            .collect::<MediaResult<Vec<_>>>()?;
        Ok(Self {
            pregaps: starts.clone(),
            starts,
            data_track,
            leadout: relative(end)?,
            origin,
        })
    }

    pub fn starts(&self) -> &[u32] {
        &self.starts
    }
    pub fn leadout(&self) -> u32 {
        self.leadout
    }
    pub fn data_start(&self) -> u32 {
        self.starts[self.data_track]
    }

    pub(super) fn set_pregaps(&mut self, starts: &[u64]) {
        for (dst, &start) in self.pregaps.iter_mut().zip(starts) {
            *dst = start.saturating_sub(self.origin) as u32;
        }
    }

    /// Zero-based track, Q index and frames from INDEX 01 (counting down in INDEX 00).
    pub fn position(&self, lba: u32) -> (usize, u8, u32) {
        let track = self
            .pregaps
            .partition_point(|&start| start <= lba)
            .saturating_sub(1);
        let start = self.starts[track];
        (track, u8::from(lba >= start), lba.abs_diff(start))
    }

    pub(super) fn audio_frame(&self, lba: u32, extents: &[AudioExtent]) -> Option<AudioFrame> {
        if lba >= self.leadout {
            return None;
        }
        let absolute = self.origin + u64::from(lba);
        let i = extents.partition_point(|extent| extent.end <= absolute);
        let extent = extents.get(i).filter(|extent| absolute >= extent.start)?;
        Some(
            if (extent.stored_start..extent.stored_end).contains(&absolute) {
                AudioFrame::Stored {
                    file: extent.file,
                    remaining: extent.stored_end - absolute,
                    frame: extent.first_frame + (absolute - extent.stored_start),
                }
            } else {
                AudioFrame::Silence
            },
        )
    }
}

impl<F: super::ReadAt> super::Disc<F> {
    /// Whether the medium is a DVD. Cooked ISO volumes, including those
    /// in CHDs, are DVDs when they have a UDF bridge or outgrow a CD.
    pub fn dvd(&self) -> bool {
        match &self.0 {
            super::Format::Track(t) => t.dvd,
            super::Format::Compressed(t) => t.dvd,
            super::Format::Chd(c) => c.dvd(),
        }
    }
    pub fn toc(&self) -> &DiscToc {
        match &self.0 {
            super::Format::Track(t) => &t.toc,
            super::Format::Compressed(t) => &t.toc,
            super::Format::Chd(c) => c.toc(),
        }
    }
    /// Serve only memory-resident sectors. A miss never calls the host VFS.
    pub fn try_read_cached_cd_sector(
        &mut self,
        lba: u32,
        dst: &mut CdSector,
    ) -> Option<MediaResult<SectorFormat>> {
        match &mut self.0 {
            super::Format::Track(t) => t.cached_cd(lba, dst),
            super::Format::Compressed(t) => t.cached_cd(lba, dst),
            super::Format::Chd(c) => c.cached_cd(lba, dst),
        }
    }

    /// Reads a controller sector at a physical LBA relative to track 1 INDEX 01.
    pub fn read_cd_sector(&mut self, lba: u32, dst: &mut CdSector) -> MediaResult<SectorFormat> {
        match &mut self.0 {
            super::Format::Track(t) => t.read_cd(lba, dst),
            super::Format::Compressed(t) => t.read_cd(lba, dst),
            super::Format::Chd(c) => c.read_cd(lba, dst),
        }
    }
}

pub(super) fn copy_cd(mode: Mode, src: &[u8], dst: &mut CdSector) -> MediaResult<SectorFormat> {
    let format = mode.cd_format(src)?;
    let len = if format == SectorFormat::Cooked {
        SECTOR_SIZE
    } else {
        RAW_SIZE
    };
    dst[..len].copy_from_slice(src.get(..len).ok_or(MediaError::Truncated)?);
    Ok(format)
}

/// Territory decoded from the data track's license sector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Region {
    Japan,
    NorthAmerica,
    Europe,
}

pub type DiscSerial = ([u8; 4], u32);

/// Parse a standard Sony catalog basename (e.g. `SLES_038.07` or `PBPX_952.01`)
/// into its uppercase four-letter prefix and five-digit number.
pub fn parse_serial(name: &[u8]) -> Option<DiscSerial> {
    let name: &[u8; 11] = name.try_into().ok()?;
    if name[4] != b'_'
        || !name[..4].iter().all(u8::is_ascii_alphabetic)
        || name[8] != b'.'
        || !name[5..8].iter().chain(&name[9..]).all(u8::is_ascii_digit)
    {
        return None;
    }
    let mut letters: [u8; 4] = name[..4].try_into().ok()?;
    letters.make_ascii_uppercase();
    let number = name[5..8]
        .iter()
        .chain(&name[9..])
        .fold(0u32, |acc, &d| acc * 10 + u32::from(d - b'0'));
    Some((letters, number))
}

impl Region {
    /// Sony's product code in a boot path (e.g. SLES_038.07). Callers verify
    /// that SYSTEM.CNF actually names a readable executable before using it.
    pub(super) fn from_boot_name(name: &[u8]) -> Option<Self> {
        let (code, _) = parse_serial(name)?;
        match &code {
            b"SCUS" | b"SLUS" => Some(Self::NorthAmerica),
            b"SCES" | b"SLES" => Some(Self::Europe),
            b"SCPS" | b"SLPS" | b"SLPM" | b"PAPX" | b"PBPX" => Some(Self::Japan),
            _ => None,
        }
    }

    pub(super) fn from_exe_header(header: &super::Sector) -> Option<Self> {
        let title = header[0x4c..].split(|&c| c == 0).next()?;
        match title.strip_prefix(b"Sony Computer Entertainment Inc. for ")? {
            b"North America area" => Some(Self::NorthAmerica),
            b"Europe area" => Some(Self::Europe),
            b"Japan area" => Some(Self::Japan),
            _ => None,
        }
    }

    pub fn from_license(sector: &super::Sector) -> Option<Self> {
        let license = sector[..80].split(|&b| b == 0).next()?;
        let matches = |text: &[u8]| {
            license
                .iter()
                .copied()
                .filter(|&b| b != b' ')
                .eq(text.iter().copied())
        };
        if matches(b"LicensedbySonyComputerEntertainmentAmerica") {
            Some(Self::NorthAmerica)
        } else if matches(b"LicensedbySonyComputerEntertainmentEurope") {
            Some(Self::Europe)
        } else if matches(b"LicensedbySonyComputerEntertainmentInc.") {
            Some(Self::Japan)
        } else {
            None
        }
    }
}
