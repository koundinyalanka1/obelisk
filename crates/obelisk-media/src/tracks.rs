use crate::cd::{AudioExtent, AudioFrame};
use std::ffi::CStr;

use super::{
    MediaError, MediaResult, Mode, RAW_HEADER, RAW_SIZE, ReadAt, SECTOR_SIZE, SYNC, Sector,
    SectorReader, Source,
};

mod cue;
#[cfg(test)]
mod tests;

fn whole_frames(bytes: u64, stride: u64) -> MediaResult<u64> {
    if bytes == 0 || !bytes.is_multiple_of(stride) {
        return Err(MediaError::Truncated);
    }
    Ok(bytes / stride)
}

pub(super) struct Track<F: ReadAt> {
    ahead: Vec<u8>,
    cached: std::ops::Range<u32>,
    files: Vec<F>,
    data_file: usize,
    audio: Vec<AudioExtent>,
    pub(super) mode: Mode,
    byte_start: u64,
    count: u32,
    pub(super) toc: crate::DiscToc,
    pub(super) dvd: bool,
}

impl<F: ReadAt> Track<F> {
    fn window(file: F, mode: Mode, first: u64, end: u64) -> MediaResult<Self> {
        Self::from_files(vec![file], 0, mode, first, end)
    }

    fn from_files(
        files: Vec<F>,
        data_file: usize,
        mode: Mode,
        first: u64,
        end: u64,
    ) -> MediaResult<Self> {
        let stride = mode.stride();
        let count = end.checked_sub(first).ok_or(MediaError::Invalid)?;
        let byte_end = end.checked_mul(stride).ok_or(MediaError::Limit)?;
        if count == 0 || byte_end > files[data_file].byte_len() {
            return Err(MediaError::Truncated);
        }
        let count = u32::try_from(count).map_err(|_| MediaError::Limit)?;
        Ok(Self {
            ahead: vec![0; 16 * RAW_SIZE],
            cached: 0..0,
            files,
            data_file,
            audio: Vec::new(),
            mode,
            byte_start: first.checked_mul(stride).ok_or(MediaError::Limit)?,
            count,
            toc: crate::DiscToc::single(count),
            dvd: false,
        })
    }

    // Only controller traffic can prime this window. Format detection
    // and boot metadata reads must leave the first VFS transfer visible.
    pub(super) fn stream_dvd(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        debug_assert!(self.dvd && self.mode == Mode::Cooked);
        if lba >= self.count {
            return Err(MediaError::Truncated);
        }
        if !self.cached.contains(&lba) {
            let pos = self.byte_start + u64::from(lba) * SECTOR_SIZE as u64;
            self.fill_cache(
                self.data_file,
                lba,
                pos,
                SECTOR_SIZE,
                u64::from(self.count - lba),
            )?;
        }
        let start = (lba - self.cached.start) as usize * SECTOR_SIZE;
        dst.copy_from_slice(&self.ahead[start..start + SECTOR_SIZE]);
        Ok(())
    }

    pub(super) fn cached_cd(
        &self,
        lba: u32,
        dst: &mut crate::CdSector,
    ) -> Option<MediaResult<crate::SectorFormat>> {
        if !self.cached.contains(&lba) {
            return None;
        }
        let index = (lba - self.cached.start) as usize;
        if self.toc.audio_frame(lba, &self.audio).is_some() {
            dst.copy_from_slice(&self.ahead[index * RAW_SIZE..(index + 1) * RAW_SIZE]);
            return Some(Ok(crate::SectorFormat::Audio));
        }
        Some(crate::cd::copy_cd(
            self.mode,
            &self.ahead[index * self.mode.stride() as usize..],
            dst,
        ))
    }

    pub(super) fn read_cd(
        &mut self,
        lba: u32,
        dst: &mut crate::CdSector,
    ) -> MediaResult<crate::SectorFormat> {
        if let Some(hit) = self.cached_cd(lba, dst) {
            return hit;
        }
        // Keep speculative reads within a single stored extent, including
        // INDEX 00 and mixed-file CUE boundaries.
        let (file, offset, stride, left) = match self.toc.audio_frame(lba, &self.audio) {
            Some(AudioFrame::Stored {
                file,
                frame,
                remaining,
            }) => (file, frame * RAW_SIZE as u64, RAW_SIZE, remaining),
            Some(AudioFrame::Silence) => {
                dst.fill(0);
                return Ok(crate::SectorFormat::Audio);
            }
            None => {
                let relative = lba
                    .checked_sub(self.toc.data_start())
                    .ok_or(MediaError::Unsupported)?;
                if relative >= self.count {
                    return Err(MediaError::Truncated);
                }
                let stride = self.mode.stride();
                (
                    self.data_file,
                    self.byte_start + u64::from(relative) * stride,
                    stride as usize,
                    u64::from(self.count - relative),
                )
            }
        };
        self.fill_cache(file, lba, offset, stride, left)?;
        self.cached_cd(lba, dst).ok_or(MediaError::Invalid)?
    }

    fn fill_cache(
        &mut self,
        file: usize,
        lba: u32,
        offset: u64,
        stride: usize,
        left: u64,
    ) -> MediaResult<()> {
        self.cached = 0..0;
        let mut count = left.min(16) as u32;
        if let Err(err) =
            self.files[file].read_exact_at(offset, &mut self.ahead[..count as usize * stride])
        {
            // Failure beyond the requested sector must not make it unreadable.
            if count == 1 {
                return Err(err);
            }
            self.files[file].read_exact_at(offset, &mut self.ahead[..stride])?;
            count = 1;
        }
        self.cached = lba..lba.checked_add(count).ok_or(MediaError::Limit)?;
        Ok(())
    }
}

impl<F: ReadAt> SectorReader for Track<F> {
    fn sector_count(&self) -> u32 {
        self.count
    }

    fn disc_span(&self) -> u32 {
        self.toc.leadout() - self.toc.data_start()
    }

    fn read_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        if lba >= self.count {
            return Err(MediaError::Truncated);
        }
        let stride = self.mode.stride();
        let pos = u64::from(lba)
            .checked_mul(stride)
            .and_then(|delta| self.byte_start.checked_add(delta))
            .ok_or(MediaError::Limit)?;
        let file = &mut self.files[self.data_file];
        if pos.checked_add(stride).ok_or(MediaError::Limit)? > file.byte_len() {
            return Err(MediaError::Truncated);
        }
        if self.mode == Mode::Cooked {
            return file.read_exact_at(pos, dst);
        }
        let mut raw = [0; RAW_SIZE];
        file.read_exact_at(pos, &mut raw)?;
        self.mode.copy_payload(&raw, dst)
    }
}

fn cooked_signature<F: ReadAt>(file: &mut F) -> MediaResult<bool> {
    const DESCRIPTOR: u64 = 16 * SECTOR_SIZE as u64;
    let mut header = [0; 7];
    if file.byte_len() < DESCRIPTOR + header.len() as u64 {
        return Ok(false);
    }
    file.read_exact_at(DESCRIPTOR, &mut header)?;
    Ok(iso_descriptor(&header))
}

pub(super) fn iso_descriptor(header: &[u8]) -> bool {
    matches!(header.first(), Some(0..=3 | 255)) && header.get(1..7) == Some(b"CD001\x01")
}

pub(super) const CD_FRAMES: u64 = 99 * 60 * 75;

/// DVD-ROM media carry a UDF volume recognition sequence after the ISO 9660
/// descriptors, and PS2 firmware relies on that bridge layout. A cooked image
/// without one is a CD unless it holds more than a 99-minute CD can.
pub(super) fn dvd_layout(
    frames: u64,
    mut read: impl FnMut(u64, &mut [u8; 6]) -> MediaResult<()>,
) -> MediaResult<bool> {
    if frames > CD_FRAMES {
        return Ok(true);
    }
    let mut id = [0; 6];
    for lba in 17..frames.min(32) {
        read(lba, &mut id)?;
        if matches!(&id[1..], b"NSR02" | b"NSR03") {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn open<S: Source>(
    fs: &S,
    path: &CStr,
    mut file: S::File,
) -> MediaResult<Track<S::File>> {
    let len = file.byte_len();
    let mut header = [0; RAW_HEADER];
    let used = len.min(RAW_HEADER as u64) as usize;
    let prefix = &mut header[..used];
    file.read_exact_at(0, prefix)?;
    let raw = prefix.starts_with(&SYNC).then(|| {
        let mode = Mode::from_raw(prefix)?;
        Ok((mode, whole_frames(len, mode.stride())?))
    });
    let cooked = match &raw {
        Some(Ok(_)) if !len.is_multiple_of(SECTOR_SIZE as u64) => false,
        _ => cooked_signature(&mut file)?,
    };
    let (mode, frames) = match (raw, cooked) {
        (Some(Ok(_)), true) => return Err(MediaError::Ambiguous),
        (Some(Ok(layout)), _) => layout,
        (_, true) => (Mode::Cooked, whole_frames(len, Mode::Cooked.stride())?),
        (Some(Err(error)), false) => return Err(error),
        (None, false) => return cue::open(fs, path, file, prefix),
    };
    image(file, mode, frames)
}

pub(super) fn compressed<F: ReadAt>(file: F) -> MediaResult<Track<super::cso::Image<F>>> {
    let mut file = super::cso::Image::open(file)?;
    if !cooked_signature(&mut file)? {
        return Err(MediaError::Invalid);
    }
    let frames = file.byte_len() / SECTOR_SIZE as u64;
    image(file, Mode::Cooked, frames)
}

fn image<F: ReadAt>(mut file: F, mode: Mode, frames: u64) -> MediaResult<Track<F>> {
    let dvd = mode == Mode::Cooked
        && dvd_layout(frames, |lba, id| {
            file.read_exact_at(lba * SECTOR_SIZE as u64, id)
        })?;
    let mut track = Track::window(file, mode, 0, frames)?;
    track.dvd = dvd;
    Ok(track)
}
