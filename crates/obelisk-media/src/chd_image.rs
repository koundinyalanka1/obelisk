use super::{MediaError, MediaResult, ReadAt, Sector, SectorReader};
use crate::{DiscPolicy, Mode};
use chd::Chd;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

mod map;
mod optical;
#[cfg(test)]
mod tests;

const HEADER_SIZE: usize = 124;
const CD_UNIT: u32 = 2448;
const DVD_UNIT: u32 = 2048;

fn field<const N: usize>(data: &[u8], offset: usize) -> MediaResult<[u8; N]> {
    data.get(offset..)
        .and_then(|tail| tail.first_chunk())
        .copied()
        .ok_or(MediaError::Truncated)
}

fn extent(offset: u64, size: u64, file_len: u64) -> MediaResult<Range<u64>> {
    let end = offset.checked_add(size).ok_or(MediaError::Invalid)?;
    if end > file_len {
        return Err(MediaError::Truncated);
    }
    Ok(offset..end)
}

fn vacant(ranges: &[Range<u64>], span: &Range<u64>) -> MediaResult<usize> {
    let i = ranges.partition_point(|used| used.end <= span.start);
    if ranges.get(i).is_some_and(|used| used.start < span.end) {
        return Err(MediaError::Invalid);
    }
    Ok(i)
}

fn decode_error(error: chd::Error) -> MediaError {
    match error {
        chd::Error::ReadError => MediaError::Truncated,
        chd::Error::OutOfMemory => MediaError::Limit,
        chd::Error::RequiresParent
        | chd::Error::UnsupportedVersion
        | chd::Error::UnsupportedFormat => MediaError::Unsupported,
        chd::Error::Unknown | chd::Error::FileNotFound => MediaError::Io,
        _ => MediaError::Invalid,
    }
}

fn io_error(error: MediaError) -> io::Error {
    match error {
        MediaError::Truncated => io::ErrorKind::UnexpectedEof,
        MediaError::Io => io::ErrorKind::Other,
        MediaError::Limit => io::ErrorKind::OutOfMemory,
        _ => io::ErrorKind::InvalidData,
    }
    .into()
}

struct Stream<F> {
    file: F,
    len: u64,
    pos: u64,
    header: [u8; HEADER_SIZE],
    map_header: Option<(u64, [u8; 16])>,
    split_cd_hunk: Option<u32>,
}

impl<F> Stream<F> {
    fn snapshot(&self) -> Option<&[u8]> {
        if self.pos < HEADER_SIZE as u64 {
            return self.header.get(self.pos as usize..);
        }
        let (start, bytes) = self.map_header.as_ref()?;
        let i = usize::try_from(self.pos.checked_sub(*start)?).ok()?;
        bytes.get(i..).filter(|tail| !tail.is_empty())
    }
}

impl<F: ReadAt> Read for Stream<F> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let size = if let Some(src) = self.snapshot() {
            let n = src.len().min(dst.len());
            dst[..n].copy_from_slice(&src[..n]);
            n
        } else {
            let end = self
                .map_header
                .as_ref()
                .map(|(offset, _)| *offset)
                .filter(|&offset| self.pos < offset)
                .unwrap_or(self.len);
            let n = end.saturating_sub(self.pos).min(dst.len() as u64) as usize;
            if n != 0 {
                self.file
                    .read_exact_at(self.pos, &mut dst[..n])
                    .map_err(io_error)?;
                if let Some(hunk) = self.split_cd_hunk {
                    check_cd_stream(hunk, &dst[..n]).map_err(io_error)?;
                }
            }
            n
        };
        self.pos += size as u64;
        Ok(size)
    }
}

impl<F> Seek for Stream<F> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

fn check_cd_stream(hunk: u32, input: &[u8]) -> MediaResult<()> {
    let ecc = (hunk / CD_UNIT).div_ceil(8) as usize;
    let width = if hunk < 65536 { 2 } else { 3 };
    let (length, streams) = input
        .get(ecc..)
        .and_then(|tail| tail.split_at_checked(width))
        .ok_or(MediaError::Invalid)?;
    let base = length.iter().fold(0usize, |n, &b| (n << 8) | b as usize);
    if base == 0 || base >= streams.len() {
        return Err(MediaError::Invalid);
    }
    Ok(())
}

pub(super) struct ChdDisc<F: ReadAt> {
    image: Chd<Stream<F>>,
    geometry: map::Geometry,
    dvd: bool,
    layout: optical::DataTrack,
    roots: Vec<u32>,
    decoded: Vec<u8>,
    compressed: Vec<u8>,
    cached: Option<u32>,
    older: (Option<u32>, Vec<u8>),
    poisoned: bool,
}

impl<F: ReadAt> ChdDisc<F> {
    pub(super) fn open(file: F, policy: DiscPolicy) -> MediaResult<Self> {
        if !cfg!(panic = "unwind") {
            return Err(MediaError::Unsupported);
        }
        catch_unwind(AssertUnwindSafe(|| Self::open_inner(file, policy)))
            .unwrap_or(Err(MediaError::Invalid))
    }

    fn open_inner(mut file: F, policy: DiscPolicy) -> MediaResult<Self> {
        let len = file.byte_len();
        let header = map::Header::read(&mut file, len)?;
        let mut reserved = vec![0..HEADER_SIZE as u64, header.map.clone()];
        let layout = optical::read_layout(&mut file, len, &header, &mut reserved)?;
        if let Some(start) = header.first_block {
            vacant(&reserved, &extent(start, 1, len)?)?;
        }
        let stream = Stream {
            file,
            len,
            pos: 0,
            header: header.raw,
            map_header: header.map_header.map(|bytes| (header.map.start, bytes)),
            split_cd_hunk: None,
        };
        let image = Chd::open(stream, None).map_err(decode_error)?;
        let (roots, scratch_size) = header.validate_map(image.map(), len, &reserved)?;
        let mut compressed = Vec::new();
        compressed
            .try_reserve_exact(scratch_size)
            .map_err(|_| MediaError::Limit)?;
        let decoded = vec![0; header.geometry.hunk as usize];
        let mut disc = Self {
            image,
            dvd: header.geometry.unit == DVD_UNIT,
            geometry: header.geometry,
            layout,
            roots,
            older: (None, vec![0; decoded.len()]),
            decoded,
            compressed,
            cached: None,
            poisoned: false,
        };
        if !disc.layout.continuations.is_empty() {
            disc.verify_continuations(policy)?;
        }
        // A DVD container records 2048-byte units even for a cooked CD
        // image. Classify ISO volumes just like the same uncompressed
        // sectors. Preserve the tag for other media and skip large images.
        let frames = u64::from(disc.layout.count);
        if disc.dvd
            && (17..=crate::tracks::CD_FRAMES).contains(&frames)
            && crate::tracks::iso_descriptor(disc.frame(16)?)
        {
            disc.dvd = crate::tracks::dvd_layout(frames, |lba, id| {
                id.copy_from_slice(&disc.frame(lba as u32)?[..6]);
                Ok(())
            })?;
        }
        Ok(disc)
    }

    fn load(&mut self, index: u32) -> MediaResult<()> {
        if self.poisoned {
            return Err(MediaError::Invalid);
        }
        let root = if self.roots.is_empty() {
            index
        } else {
            *self.roots.get(index as usize).ok_or(MediaError::Invalid)?
        };
        if self.cached == Some(root) {
            return Ok(());
        }
        // Root identity also handles self-referenced compressed hunks.
        std::mem::swap(&mut self.cached, &mut self.older.0);
        std::mem::swap(&mut self.decoded, &mut self.older.1);
        if self.cached == Some(root) {
            return Ok(());
        }
        let entry = self
            .image
            .map()
            .get_entry(root as usize)
            .ok_or(MediaError::Invalid)?;
        let split = match map::Block::from_entry(entry)? {
            map::Block::Stored { codec: Some(i), .. } => {
                self.geometry.codecs[i] == map::Codec::CdSplit
            }
            map::Block::Stored { codec: None, .. } | map::Block::Zero => false,
            map::Block::Reference(_) => return Err(MediaError::Invalid),
        };
        self.image.inner().split_cd_hunk = split.then_some(self.geometry.hunk);
        self.cached = None;
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.image
                .hunk(root)?
                .read_hunk_in(&mut self.compressed, &mut self.decoded)
        }));
        let size = match result {
            Ok(result) => result.map_err(decode_error)?,
            Err(_) => {
                self.poisoned = true;
                return Err(MediaError::Invalid);
            }
        };
        if size != self.decoded.len() {
            return Err(MediaError::Truncated);
        }
        self.cached = Some(root);
        Ok(())
    }
}

impl<F: ReadAt> SectorReader for ChdDisc<F> {
    fn sector_count(&self) -> u32 {
        self.layout.count
    }

    fn disc_span(&self) -> u32 {
        self.layout.toc.leadout() - self.layout.toc.data_start()
    }

    fn read_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        let mode = self.layout.mode;
        mode.copy_payload(self.frame(lba)?, dst)
    }
}
impl<F: ReadAt> ChdDisc<F> {
    pub(super) fn dvd(&self) -> bool {
        self.dvd
    }
    pub(super) fn toc(&self) -> &crate::DiscToc {
        &self.layout.toc
    }
    pub(super) fn cached_cd(
        &mut self,
        lba: u32,
        dst: &mut crate::CdSector,
    ) -> Option<MediaResult<crate::SectorFormat>> {
        let frame = match self.layout.toc.audio_frame(lba, &self.layout.audio) {
            Some(crate::cd::AudioFrame::Silence) => {
                dst.fill(0);
                return Some(Ok(crate::SectorFormat::Audio));
            }
            Some(crate::cd::AudioFrame::Stored { frame, .. }) => u32::try_from(frame).ok()?,
            None => self
                .frame_index(lba.checked_sub(self.layout.toc.data_start())?)
                .ok()?,
        };
        let index = frame / (self.geometry.hunk / self.geometry.unit);
        let root = if self.roots.is_empty() {
            index
        } else {
            *self.roots.get(index as usize)?
        };
        if self.cached != Some(root) && self.older.0 != Some(root) {
            return None;
        }
        Some(self.read_cd(lba, dst))
    }

    pub(super) fn read_cd(
        &mut self,
        lba: u32,
        dst: &mut crate::CdSector,
    ) -> MediaResult<crate::SectorFormat> {
        if let Some(audio) = self.layout.toc.audio_frame(lba, &self.layout.audio) {
            match audio {
                crate::cd::AudioFrame::Silence => dst.fill(0),
                crate::cd::AudioFrame::Stored { frame, .. } => {
                    // CHD CD audio stores 16-bit samples most significant byte first.
                    let sector =
                        self.stored_frame(u32::try_from(frame).map_err(|_| MediaError::Limit)?)?;
                    for (sample, input) in dst
                        .as_chunks_mut::<2>()
                        .0
                        .iter_mut()
                        .zip(sector.as_chunks::<2>().0)
                    {
                        sample.copy_from_slice(&[input[1], input[0]]);
                    }
                }
            }
            return Ok(crate::SectorFormat::Audio);
        }
        let lba = lba
            .checked_sub(self.layout.toc.data_start())
            .ok_or(MediaError::Unsupported)?;
        let mode = self.layout.mode;
        crate::cd::copy_cd(mode, self.frame(lba)?, dst)
    }
    /// A second independent volume or a restarted raw-sector clock makes the
    /// mapping ambiguous. Only join adjacent portions of one PS1 disc image.
    fn verify_continuations(&mut self, policy: DiscPolicy) -> MediaResult<()> {
        if self.layout.count > 450_000 - 150 {
            return Err(MediaError::Limit);
        }
        let mut volume = [0; 2048];
        self.read_user_sector(16, &mut volume)?;
        let declared = u32::from_le_bytes(volume[80..84].try_into().unwrap());
        if &volume[..7] != b"\x01CD001\x01"
            || volume[84..88] != declared.to_be_bytes()
            || declared < self.layout.count
            || (policy == DiscPolicy::Strict && declared > self.disc_span())
        {
            return Err(MediaError::Ambiguous);
        }
        for i in 0..self.layout.continuations.len() {
            let split = self.layout.continuations[i].0;
            let end = self
                .layout
                .continuations
                .get(i + 1)
                .map_or(self.layout.count, |span| span.0);
            self.verify_sector_time(split - 1)?;
            self.verify_sector_time(split)?;
            if split + 16 < end {
                let offset = if self.layout.mode == Mode::Mode1 {
                    16
                } else {
                    24
                };
                let raw = self.verify_sector_time(split + 16)?;
                if &raw[offset + 1..offset + 6] == b"CD001" {
                    return Err(MediaError::Ambiguous);
                }
            }
        }
        Ok(())
    }

    fn verify_sector_time(&mut self, lba: u32) -> MediaResult<&[u8]> {
        let mode = self.layout.mode;
        let raw = self.frame(lba)?;
        mode.cd_format(raw)?;
        let absolute = lba + 150;
        let bcd = |v: u32| ((v / 10) * 16 + v % 10) as u8;
        if raw[12..15]
            != [
                bcd(absolute / 4500),
                bcd(absolute / 75 % 60),
                bcd(absolute % 75),
            ]
        {
            return Err(MediaError::Ambiguous);
        }
        Ok(raw)
    }

    fn frame(&mut self, lba: u32) -> MediaResult<&[u8]> {
        self.stored_frame(self.frame_index(lba)?)
    }
    fn frame_index(&self, lba: u32) -> MediaResult<u32> {
        if lba >= self.layout.count {
            return Err(MediaError::Truncated);
        }
        let extra = &self.layout.continuations;
        let n = extra.partition_point(|&(start, _)| start <= lba);
        let (start, stored) = if n == 0 {
            (0, self.layout.first)
        } else {
            extra[n - 1]
        };
        stored.checked_add(lba - start).ok_or(MediaError::Invalid)
    }
    fn stored_frame(&mut self, frame: u32) -> MediaResult<&[u8]> {
        let per_hunk = self.geometry.hunk / self.geometry.unit;
        self.load(frame / per_hunk)?;
        let offset = ((frame % per_hunk) * self.geometry.unit) as usize;
        let data = &self.decoded[offset..offset + self.geometry.unit as usize];
        Ok(data)
    }
}
