mod paths;
mod playlist;
pub use playlist::read_playlist;
use std::ffi::CStr;

mod cd;
mod chd_image;
mod cso;
pub use cd::{CdSector, DiscSerial, DiscToc, Region, SectorFormat, parse_serial};
mod iso;
mod tracks;

pub use iso::{BootRecord, ElfImage, ElfSegment, identify, identify_boot};

pub const SECTOR_SIZE: usize = 2048;
pub type Sector = [u8; SECTOR_SIZE];
pub type MediaResult<T> = Result<T, MediaError>;

const RAW_SIZE: usize = 2352;
const RAW_HEADER: usize = 24;
const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Cooked,
    Mode1,
    XaForm1,
}

impl Mode {
    fn stride(self) -> u64 {
        match self {
            Self::Cooked => SECTOR_SIZE as u64,
            _ => RAW_SIZE as u64,
        }
    }

    fn from_raw(frame: &[u8]) -> MediaResult<Self> {
        let header = frame.get(..RAW_HEADER).ok_or(MediaError::Truncated)?;
        if !header.starts_with(&SYNC) {
            return Err(MediaError::Invalid);
        }
        match header[15] {
            1 => Ok(Self::Mode1),
            2 if header[16..20] != header[20..24] => Err(MediaError::Invalid),
            2 if header[18] & 0x20 != 0 => Err(MediaError::Unsupported),
            2 => Ok(Self::XaForm1),
            _ => Err(MediaError::Invalid),
        }
    }

    fn copy_payload(self, frame: &[u8], dst: &mut Sector) -> MediaResult<()> {
        if self != Self::Cooked && Self::from_raw(frame)? != self {
            return Err(MediaError::Invalid);
        }
        let start = match self {
            Self::Cooked => 0,
            Self::Mode1 => 16,
            Self::XaForm1 => 24,
        };
        dst.copy_from_slice(
            frame
                .get(start..start + SECTOR_SIZE)
                .ok_or(MediaError::Truncated)?,
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaError {
    Io,
    Truncated,
    Invalid,
    Unsupported,
    Limit,
    Ambiguous,
    Unrecognized,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Console {
    Ps1,
    Ps2,
}

pub trait ReadAt {
    fn byte_len(&self) -> u64;
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()>;
}

pub trait Source {
    type File: ReadAt;
    fn open(&self, path: &CStr) -> MediaResult<Self::File>;
}

pub trait SectorReader {
    /// User sectors in the data track; `read_user_sector` accepts `0..sector_count()`.
    fn sector_count(&self) -> u32;
    /// Sectors from the data track's LBA 0 to the end of the last track,
    /// including later tracks and their gaps. On mixed-mode discs the ISO 9660
    /// volume size covers the CD audio tracks too, so this bounds the declared
    /// volume while reads stay within the data track. Never below `sector_count`.
    fn disc_span(&self) -> u32 {
        self.sector_count()
    }
    fn read_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()>;
}

pub struct Disc<F: ReadAt>(Format<F>, Option<u32>);

pub const SINGLE_LAYER_DVD_MAX_SECTORS: u32 = 2_295_104;

enum Format<F: ReadAt> {
    Track(tracks::Track<F>),
    Compressed(Box<tracks::Track<cso::Image<F>>>),
    Chd(Box<chd_image::ChdDisc<F>>),
}

impl<F: ReadAt> Disc<F> {
    /// First LBA of layer one for an image with two verified ISO volumes.
    pub fn layer_break(&self) -> Option<u32> {
        self.1
    }

    /// Guest controller read. Keep speculative DVD reads out of the
    /// filesystem parser, which may run before a session is published.
    pub fn stream_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        match &mut self.0 {
            Format::Track(t) if t.dvd => t.stream_dvd(lba, dst),
            Format::Compressed(t) if t.dvd => t.stream_dvd(lba, dst),
            _ => self.read_user_sector(lba, dst),
        }
    }
}

impl<F: ReadAt> SectorReader for Disc<F> {
    fn sector_count(&self) -> u32 {
        match &self.0 {
            Format::Track(track) => track.sector_count(),
            Format::Compressed(track) => track.sector_count(),
            Format::Chd(chd) => chd.sector_count(),
        }
    }

    fn disc_span(&self) -> u32 {
        match &self.0 {
            Format::Track(track) => track.disc_span(),
            Format::Compressed(track) => track.disc_span(),
            Format::Chd(chd) => chd.disc_span(),
        }
    }

    fn read_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        match &mut self.0 {
            Format::Track(track) => track.read_user_sector(lba, dst),
            Format::Compressed(track) => track.read_user_sector(lba, dst),
            Format::Chd(chd) => chd.read_user_sector(lba, dst),
        }
    }
}

pub enum Content<F: ReadAt> {
    PsxExe(F),
    Ps2Elf(ElfImage),
    Disc(Disc<F>),
}

/// Whether a PS1 disc may boot when its final tracks are absent.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DiscPolicy {
    Strict,
    AllowIncompletePs1,
}

impl DiscPolicy {
    pub fn open<S: Source>(self, source: &S, path: &CStr) -> MediaResult<Content<S::File>> {
        let mut file = source.open(path)?;
        let mut magic = [0; 8];
        file.read_exact_at(0, &mut magic)?;
        let format = match &magic {
            b"PS-X EXE" => return Ok(Content::PsxExe(file)),
            [0x7f, b'E', b'L', b'F', ..] => return ElfImage::read(&mut file).map(Content::Ps2Elf),
            [b'C' | b'Z', b'I', b'S', b'O', ..] => {
                Format::Compressed(Box::new(tracks::compressed(file)?))
            }
            b"MComprHD" => Format::Chd(Box::new(chd_image::ChdDisc::open(file, self)?)),
            _ => Format::Track(tracks::open(source, path, file)?),
        };
        let mut disc = Disc(format, None);
        if disc.dvd() && disc.sector_count() > SINGLE_LAYER_DVD_MAX_SECTORS {
            disc.1 = iso::layer_break(&mut disc);
        }
        Ok(Content::Disc(disc))
    }
}

pub fn open_content<S: Source>(source: &S, path: &CStr) -> MediaResult<Content<S::File>> {
    DiscPolicy::Strict.open(source, path)
}

pub fn open_disc<S: Source>(source: &S, path: &CStr) -> MediaResult<Disc<S::File>> {
    match open_content(source, path)? {
        Content::Disc(disc) => Ok(disc),
        Content::PsxExe(_) | Content::Ps2Elf(_) => Err(MediaError::Unsupported),
    }
}
