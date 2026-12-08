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
    files: Vec<F>,
    data_file: usize,
    audio: Vec<AudioExtent>,
    mode: Mode,
    byte_start: u64,
    count: u32,
    pub(super) toc: crate::DiscToc,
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
            files,
            data_file,
            audio: Vec::new(),
            mode,
            byte_start: first.checked_mul(stride).ok_or(MediaError::Limit)?,
            count,
            toc: crate::DiscToc::single(count),
        })
    }

    pub(super) fn read_cd(
        &mut self,
        lba: u32,
        dst: &mut crate::CdSector,
    ) -> MediaResult<crate::SectorFormat> {
        if let Some(audio) = self.toc.audio_frame(lba, &self.audio) {
            match audio {
                AudioFrame::Stored { file, frame } => {
                    self.files[file].read_exact_at(frame * RAW_SIZE as u64, dst)?
                }
                AudioFrame::Silence => dst.fill(0),
            }
            return Ok(crate::SectorFormat::Audio);
        }
        let lba = lba
            .checked_sub(self.toc.data_start())
            .ok_or(MediaError::Unsupported)?;
        if lba >= self.count {
            return Err(MediaError::Truncated);
        }
        let stride = self.mode.stride();
        self.files[self.data_file].read_exact_at(
            self.byte_start + u64::from(lba) * stride,
            &mut dst[..stride as usize],
        )?;
        self.mode.cd_format(dst)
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
    Ok(matches!(header[0], 0..=3 | 255) && &header[1..6] == b"CD001" && header[6] == 1)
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
    Track::window(file, mode, 0, frames)
}
